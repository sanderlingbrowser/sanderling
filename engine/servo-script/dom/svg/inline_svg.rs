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
use js::context::JSContext;
use percent_encoding::percent_decode_str;
use resvg::usvg;
use rustc_hash::{FxHashMap, FxHashSet, FxHasher};
use style::color::{AbsoluteColor, ColorFlags, ColorSpace};
use style::computed_values::mix_blend_mode::T as MixBlendMode;
use style::properties::{ComputedValues, LonghandId, PropertyId};
use style::values::computed::url::{ComputedUrl, UrlOrNone};
use style::values::computed::{
    CSSPixelLength, Color, FillRule, FontStyle, FontWeight, LengthPercentage, SVGPaint,
    StrokeLinecap, StrokeLinejoin, TextAnchor, TransformBox, VectorEffect, Visibility,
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
use crate::dom::svg::svgimageelement::SVGImageElement;
use crate::dom::svg::svgsvgelement::SVGSVGElement;
use crate::dom::text::Text;

/// Elements below this are left out, so that a page cannot use up the stack.
const MAX_DEPTH: usize = 200;

bitflags! {
    /// Sanderling: stack bitset of non-geometry SVG attributes already written on the current
    /// element so duplicate `xlink:href` / picture attributes are never emitted twice.
    #[derive(Clone, Copy, Default)]
    struct WrittenAttrs: u8 {
        const XLINK_HREF = 1 << 0;
        const PICTURE = 1 << 1;
    }
}

/// Sanderling: Geometry attribute slots resolved from Stylo for `circle`/`ellipse`/`rect`/`image`,
/// checked in a single pass alongside `element.attrs()` instead of scanning `attrs()` 3-6 times.
const GEOM_CX: usize = 0;
const GEOM_CY: usize = 1;
const GEOM_R: usize = 2;
const GEOM_RX: usize = 3;
const GEOM_RY: usize = 4;
const GEOM_X: usize = 5;
const GEOM_Y: usize = 6;
const GEOM_WIDTH: usize = 7;
const GEOM_HEIGHT: usize = 8;

const GEOM_NAMES: [&str; 9] = [
    "cx", "cy", "r", "rx", "ry", "x", "y", "width", "height",
];

#[inline]
fn geom_slot(name: &str) -> Option<usize> {
    Some(match name {
        "cx" => GEOM_CX,
        "cy" => GEOM_CY,
        "r" => GEOM_R,
        "rx" => GEOM_RX,
        "ry" => GEOM_RY,
        "x" => GEOM_X,
        "y" => GEOM_Y,
        "width" => GEOM_WIDTH,
        "height" => GEOM_HEIGHT,
        _ => return None,
    })
}

struct GeometryOverrides {
    active: u16,
    seen: u16,
    values: [f32; 9],
}

impl GeometryOverrides {
    #[inline]
    fn empty() -> Self {
        Self {
            active: 0,
            seen: 0,
            values: [0.0; 9],
        }
    }

    #[inline]
    fn set(&mut self, slot: usize, pixels: Option<f32>) {
        if let Some(px) = pixels {
            self.active |= 1u16 << slot;
            self.values[slot] = px;
        }
    }

    fn from_style(tag_name: &str, style: &ComputedValues) -> Self {
        let mut out = Self::empty();
        match tag_name {
            "rect" => {
                let svg = style.get_svg();
                let pos = style.get_position();
                if let GenericLengthPercentageOrAuto::LengthPercentage(l) = &svg.rx {
                    out.set(GEOM_RX, lp_px(&l.0, style));
                }
                if let GenericLengthPercentageOrAuto::LengthPercentage(l) = &svg.ry {
                    out.set(GEOM_RY, lp_px(&l.0, style));
                }
                out.set(GEOM_X, lp_px(&svg.x, style));
                out.set(GEOM_Y, lp_px(&svg.y, style));
                if let GenericSize::LengthPercentage(l) = &pos.width {
                    out.set(GEOM_WIDTH, lp_px(&l.0, style));
                }
                if let GenericSize::LengthPercentage(l) = &pos.height {
                    out.set(GEOM_HEIGHT, lp_px(&l.0, style));
                }
            },
            "circle" => {
                let svg = style.get_svg();
                out.set(GEOM_CX, lp_px(&svg.cx, style));
                out.set(GEOM_CY, lp_px(&svg.cy, style));
                out.set(GEOM_R, lp_px(&svg.r.0, style));
            },
            "ellipse" => {
                let svg = style.get_svg();
                out.set(GEOM_CX, lp_px(&svg.cx, style));
                out.set(GEOM_CY, lp_px(&svg.cy, style));
                if let GenericLengthPercentageOrAuto::LengthPercentage(l) = &svg.rx {
                    out.set(GEOM_RX, lp_px(&l.0, style));
                }
                if let GenericLengthPercentageOrAuto::LengthPercentage(l) = &svg.ry {
                    out.set(GEOM_RY, lp_px(&l.0, style));
                }
            },
            "image" => {
                let svg = style.get_svg();
                let pos = style.get_position();
                out.set(GEOM_X, lp_px(&svg.x, style));
                out.set(GEOM_Y, lp_px(&svg.y, style));
                if let GenericSize::LengthPercentage(l) = &pos.width {
                    out.set(GEOM_WIDTH, lp_px(&l.0, style));
                }
                if let GenericSize::LengthPercentage(l) = &pos.height {
                    out.set(GEOM_HEIGHT, lp_px(&l.0, style));
                }
            },
            _ => {},
        }
        out
    }
}

/// Sanderling: Returns true when `name` is an SVG presentation attribute that Stylo
/// synthesizes into `ComputedValues` and `write_style` emits, so emitting the raw attribute
/// would be redundant and force `usvg` to parse and deduplicate it twice.
#[inline]
fn is_handled_by_write_style(
    name: &str,
    style: &ComputedValues,
    is_root: bool,
    emits_font: bool,
) -> bool {
    match name {
        "color"
        | "fill-opacity"
        | "fill-rule"
        | "stroke-opacity"
        | "stroke-width"
        | "stroke-linecap"
        | "stroke-linejoin"
        | "stroke-miterlimit"
        | "stroke-dasharray"
        | "stroke-dashoffset"
        | "text-anchor" => true,
        "fill" => !matches!(
            style.get_inherited_svg().fill.kind,
            SVGPaintKind::ContextFill | SVGPaintKind::ContextStroke
        ),
        "stroke" => !matches!(
            style.get_inherited_svg().stroke.kind,
            SVGPaintKind::ContextFill | SVGPaintKind::ContextStroke
        ),
        "visibility"
        | "opacity"
        | "display"
        | "stop-color"
        | "stop-opacity"
        | "flood-color"
        | "flood-opacity"
        | "lighting-color" => !is_root,
        "font-family" | "font-size" | "font-style" | "font-weight" | "letter-spacing" => {
            emits_font
        },
        _ => false,
    }
}

/// Sanderling: Returns true for attributes that may contain `url(#id)` references.
#[inline]
fn may_contain_url(name: &str) -> bool {
    matches!(
        name,
        "fill"
            | "stroke"
            | "clip-path"
            | "mask"
            | "mask-image"
            | "filter"
            | "marker"
            | "marker-start"
            | "marker-mid"
            | "marker-end"
            | "style"
    )
}

/// Sanderling: Fast inline parser for plain ASCII decimal/px lengths (e.g. `12`, `-4.5`, `100px`)
/// used to compare geometry attributes against Stylo computed pixels without `str::parse::<f32>`.
#[inline]
fn parse_fast_px(raw: &str) -> Option<f32> {
    let s = raw.trim();
    let s = s.strip_suffix("px").unwrap_or(s);
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut i = 0;
    let neg = if bytes[0] == b'-' {
        i = 1;
        true
    } else if bytes[0] == b'+' {
        i = 1;
        false
    } else {
        false
    };
    if i >= bytes.len() {
        return None;
    }
    let mut int_part: u64 = 0;
    let mut digits = 0u32;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_digit() {
            if digits >= 15 {
                return s.parse::<f32>().ok();
            }
            int_part = int_part * 10 + (b - b'0') as u64;
            digits += 1;
            i += 1;
        } else {
            break;
        }
    }
    if i == bytes.len() {
        if digits == 0 {
            return None;
        }
        let v = int_part as f32;
        return Some(if neg { -v } else { v });
    }
    if bytes[i] == b'.' {
        i += 1;
        let mut frac: u64 = 0;
        let mut frac_digits = 0u32;
        while i < bytes.len() {
            let b = bytes[i];
            if b.is_ascii_digit() {
                if frac_digits < 9 {
                    frac = frac * 10 + (b - b'0') as u64;
                    frac_digits += 1;
                } else {
                    return s.parse::<f32>().ok();
                }
                i += 1;
            } else {
                return s.parse::<f32>().ok();
            }
        }
        if digits == 0 && frac_digits == 0 {
            return None;
        }
        const POW10: [f64; 10] = [
            1.0,
            10.0,
            100.0,
            1_000.0,
            10_000.0,
            100_000.0,
            1_000_000.0,
            10_000_000.0,
            100_000_000.0,
            1_000_000_000.0,
        ];
        let v = (int_part as f64 + frac as f64 / POW10[frac_digits as usize]) as f32;
        return Some(if neg { -v } else { v });
    }
    s.parse::<f32>().ok()
}

/// Sanderling: Fast zero-`fmt` float formatter for common values (`0`, `1`, and exact integers)
/// with `write!` fallback for fractional floats.
#[inline]
fn push_f32(out: &mut String, val: f32) {
    if val == 0.0 {
        out.push('0');
        return;
    }
    if val == 1.0 {
        out.push('1');
        return;
    }
    if val.fract() == 0.0 && (-2_000_000.0..=2_000_000.0).contains(&val) {
        let mut n = val as i32;
        if n < 0 {
            out.push('-');
            n = -n;
        }
        let mut buf = [0u8; 10];
        let mut pos = buf.len();
        let mut u = n as u32;
        while u > 0 {
            pos -= 1;
            buf[pos] = b'0' + (u % 10) as u8;
            u /= 10;
        }
        if let Ok(s) = std::str::from_utf8(&buf[pos..]) {
            out.push_str(s);
            return;
        }
    }
    _ = write!(out, "{val}");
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
        xml: String::with_capacity(1024),
        page: page.into(),
        ..Default::default()
    };
    writer.root = DomRoot::downcast(DomRoot::from_ref(svg));
    writer.element(svg, None, None, 0, false);

    // What the drawing refers to in other places of the page, and what that refers to.
    let mut others = String::new();
    while let Some(id) = writer.wanted.pop() {
        if writer.ids.contains(&id) {
            continue;
        }
        if let Some(element) = find(cx, svg, &id) {
            let main = std::mem::take(&mut writer.xml);
            writer.element(&element, None, None, 1, false);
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
        writer.xml.reserve(others.len() + "<defs></defs>".len());
        writer.xml.insert_str(end, "</defs>");
        writer.xml.insert_str(end, &others);
        writer.xml.insert_str(end, "<defs>");
    }
    writer.xml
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
    /// Sanderling: reusable buffer for the current element's `style="..."` attribute so we don't
    /// allocate a new `String` for every element in the SVG tree.
    style_buf: String,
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
    fn element(
        &mut self,
        element: &Element,
        parent: Option<&ComputedValues>,
        emitted_font: Option<&ComputedValues>,
        depth: usize,
        parent_collects_text: bool,
    ) {
        let name = element.local_name();
        let name_str: &str = &**name;
        // Sanderling: skip non-rendered elements ignored by `usvg` (especially `<title>`
        // tooltips attached to every bar/dot in chart libraries like Observable Plot).
        if !element.is_svg_element() ||
            depth > MAX_DEPTH ||
            !is_plain_name(name_str) ||
            matches!(
                name_str,
                "script"
                    | "foreignObject"
                    | "title"
                    | "desc"
                    | "metadata"
                    | "animate"
                    | "animateTransform"
                    | "animateMotion"
                    | "set"
                    | "mpath"
            )
        {
            return;
        }
        // Sanderling: Servo's Stylo already resolves `<style>` rules into `ComputedValues`, so
        // skip emitting `<style>` into the `usvg` XML unless it mentions one of the few
        // properties in `FROM_STYLE_ATTRIBUTE` that `write_style` does not emit. This avoids
        // `usvg`'s `simplecss` parsing/matching and keeps inherited style diffing exact.
        if name_str == "style" {
            let needs_style_block = element.upcast::<Node>().children().any(|child| {
                child.is::<Text>() && {
                    let data = child.downcast::<CharacterData>().unwrap().data();
                    FROM_STYLE_ATTRIBUTE
                        .iter()
                        .any(|prop| data.contains(prop))
                }
            });
            if !needs_style_block {
                return;
            }
        }
        let is_root = depth == 0;
        let is_text = matches!(name_str, "text" | "tspan" | "textPath");
        // Sanderling: O(1) check whether a `<g>` directly starts with `<text>` (e.g. chart axis
        // tick label groups) so `font-*` can be hoisted once onto `<g>` and inherited by all
        // sibling `<text>`s without polluting non-text icon SVGs.
        let hoist_group_font = !is_root &&
            name_str == "g" &&
            element
                .upcast::<Node>()
                .children()
                .find_map(DomRoot::downcast::<Element>)
                .is_some_and(|child| &**child.local_name() == "text");
        let emits_font = is_text || hoist_group_font;

        self.xml.push('<');
        self.xml.push_str(name_str);
        if is_root {
            self.xml.push_str(
                " xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\"",
            );
        }

        let style = element.style_without_reflow();
        self.style_buf.clear();
        let mut written = WrittenAttrs::empty();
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
        let mut geom = match &style {
            Some(style) if !self.is_text_measured => GeometryOverrides::from_style(name_str, style),
            _ => GeometryOverrides::empty(),
        };
        for attribute in element.attrs().borrow().iter() {
            let local_name = &**attribute.local_name();
            let is_link = local_name == "xlink:href" || *attribute.namespace() == ns!(xlink);
            let attr_name = match *attribute.namespace() {
                _ if is_link && local_name.ends_with("href") => "xlink:href",
                ns!() if is_plain_name(local_name) => local_name,
                ns!(xml) if local_name == "space" => "xml:space",
                _ => continue,
            };
            if self.is_text_measured && !MEASURED_ATTRIBUTES.contains(&attr_name) {
                continue;
            }
            // The layout of the page takes care of the outer element's own style and size.
            if is_root &&
                matches!(
                    attr_name,
                    "width" | "height" | "preserveAspectRatio" | "x" | "y"
                )
            {
                continue;
            }
            if has_transform && matches!(attr_name, "transform" | "transform-origin") {
                continue;
            }
            // Event handlers, notes for scripts, non-`usvg` interaction/a11y attributes, and
            // `xmlns` set as a plain attribute by scripts.
            if matches!(
                attr_name,
                "xmlns" | "pointer-events" | "cursor" | "role" | "tabindex" | "focusable"
            ) || attr_name.starts_with("on") ||
                attr_name.starts_with("data-") ||
                attr_name.starts_with("aria-")
            {
                continue;
            }
            // Sanderling: skip raw presentation attributes that Stylo already synthesized into
            // `ComputedValues` and `write_style` emits (with parent diffing), avoiding double
            // serialization and `usvg` attribute deduplication scans.
            if !self.is_text_measured &&
                let Some(computed) = &style &&
                is_handled_by_write_style(attr_name, computed, is_root, emits_font)
            {
                continue;
            }
            let raw_value = &**attribute.value();
            if attr_name == "style" {
                if !is_root {
                    let value = local_urls(&self.page, raw_value);
                    for declaration in value.split(';') {
                        let decl_name = declaration.split(':').next().unwrap_or_default().trim();
                        if FROM_STYLE_ATTRIBUTE.contains(&decl_name) &&
                            !declaration.contains("var(")
                        {
                            self.style_buf.push_str(declaration);
                            self.style_buf.push(';');
                        }
                    }
                }
                continue;
            }
            // Sanderling: single-pass geometry override check (replaces 3-6 linear attribute
            // scans per `<rect>`/`<circle>`/`<ellipse>`/`<image>`).
            if geom.active != 0 &&
                let Some(slot) = geom_slot(attr_name)
            {
                let bit = 1u16 << slot;
                if geom.active & bit != 0 {
                    if geom.seen & bit != 0 {
                        continue;
                    }
                    geom.seen |= bit;
                    let pixels = geom.values[slot];
                    if !parse_fast_px(raw_value).is_some_and(|n| (n - pixels).abs() < 0.02) {
                        self.xml.push(' ');
                        self.xml.push_str(attr_name);
                        self.xml.push_str("=\"");
                        push_f32(&mut self.xml, pixels);
                        self.xml.push('"');
                        continue;
                    }
                }
            }
            if attr_name == "xlink:href" {
                if written.contains(WrittenAttrs::XLINK_HREF) {
                    continue;
                }
                written.insert(WrittenAttrs::XLINK_HREF);
            }
            let value = if may_contain_url(attr_name) {
                local_urls(&self.page, raw_value)
            } else {
                Cow::Borrowed(raw_value)
            };
            let value = &*value;
            match attr_name {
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
                    } else if name_str == "use" {
                        let id = self.other_file(element, value).unwrap_or_default();
                        self.xml.push_str(" xlink:href=\"#");
                        escape(&mut self.xml, &id);
                        self.xml.push('"');
                        continue;
                    }
                },
                _ if may_contain_url(attr_name) => want_urls(&mut self.wanted, value),
                _ => {},
            }
            self.xml.push(' ');
            self.xml.push_str(attr_name);
            self.xml.push_str("=\"");
            escape(&mut self.xml, value);
            self.xml.push('"');
        }
        // Emit any stylesheet-driven geometry attributes that were absent from `element.attrs()`.
        let missing_geom = geom.active & !geom.seen;
        if missing_geom != 0 {
            for (slot, attr_name) in GEOM_NAMES.iter().enumerate() {
                if missing_geom & (1u16 << slot) != 0 {
                    let pixels = geom.values[slot];
                    if pixels != 0.0 {
                        self.xml.push(' ');
                        self.xml.push_str(attr_name);
                        self.xml.push_str("=\"");
                        push_f32(&mut self.xml, pixels);
                        self.xml.push('"');
                    }
                }
            }
        }
        if !self.style_buf.is_empty() {
            if self.style_buf.contains("url(") {
                let rewritten = match local_urls(&self.page, &self.style_buf) {
                    Cow::Owned(rewritten) => Some(rewritten),
                    Cow::Borrowed(_) => None,
                };
                if let Some(rewritten) = rewritten {
                    self.style_buf = rewritten;
                }
                want_urls(&mut self.wanted, &self.style_buf);
            }
        }

        if self.is_text_measured {
            self.style_buf.clear();
            write_text_style(&mut self.style_buf, style.as_deref());
        } else if let Some(style) = &style {
            write_style(
                &mut self.style_buf,
                &mut self.wanted,
                name_str,
                style,
                parent,
                emitted_font,
                is_root,
                emits_font,
            );
        }
        if !self.style_buf.is_empty() {
            self.xml.push_str(" style=\"");
            escape(&mut self.xml, &self.style_buf);
            self.xml.push('"');
        }
        self.xml.push('>');

        let content_start = self.xml.len();
        let child_parent = style.as_deref().or(parent);
        let child_emitted_font = if emits_font && style.is_some() {
            style.as_deref()
        } else {
            emitted_font
        };
        // Sanderling: `usvg` only reads XML text nodes inside text elements, `<style>`, or
        // `<a>` nested within text; skipping whitespace/text nodes elsewhere cuts XML and
        // `roxmltree` work.
        let collect_text = is_text ||
            matches!(name_str, "tref" | "style") ||
            (parent_collects_text && name_str == "a");
        let is_foreign = !self.is_measuring && shows_foreign_object(element);
        for child in element.upcast::<Node>().children() {
            if is_foreign {
                break;
            }
            if let Some(child) = child.downcast::<Element>() {
                self.element(
                    child,
                    child_parent,
                    child_emitted_font,
                    depth + 1,
                    collect_text,
                );
            } else if collect_text && child.is::<Text>() {
                let text = child.downcast::<CharacterData>().unwrap();
                escape(&mut self.xml, &text.data());
            }
        }
        // Sanderling: emit self-closing `<elem .../>` for empty leaf shapes (except root `<svg>`
        // where `serialize` may append `<defs>` before `</svg>`).
        if !is_root && self.xml.len() == content_start {
            self.xml.pop();
            self.xml.push_str("/>");
        } else {
            self.xml.push_str("</");
            self.xml.push_str(name_str);
            self.xml.push('>');
        }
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
        // Sanderling: emit compact `translate(...)` for pure translations and avoid `std::fmt`
        // for integer/0/1 matrix entries.
        if a == 1.0 && b == 0.0 && c == 0.0 && d == 1.0 {
            self.xml.push_str(" transform=\"translate(");
            push_f32(&mut self.xml, e);
            if f != 0.0 {
                self.xml.push(' ');
                push_f32(&mut self.xml, f);
            }
            self.xml.push_str(")\"");
        } else {
            self.xml.push_str(" transform=\"matrix(");
            push_f32(&mut self.xml, a);
            self.xml.push(' ');
            push_f32(&mut self.xml, b);
            self.xml.push(' ');
            push_f32(&mut self.xml, c);
            self.xml.push(' ');
            push_f32(&mut self.xml, d);
            self.xml.push(' ');
            push_f32(&mut self.xml, e);
            self.xml.push(' ');
            push_f32(&mut self.xml, f);
            self.xml.push_str(")\"");
        }
        true
    }

    /// The space that an element takes up without its own transform: x, y, width, height.
    fn bounds(&self, element: &Element, depth: usize) -> (f32, f32, f32, f32) {
        let number = |name: &LocalName| {
            element
                .get_attribute_string_ref(name)
                .and_then(|value| (&**value.value()).trim().parse::<f32>().ok())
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
        if let Some(bounds) = simple {
            return bounds;
        }

        // The drawing library knows about the others.
        let mut writer = Writer {
            is_measuring: true,
            viewport: self.viewport,
            ..Default::default()
        };
        writer.element(element, None, None, depth.max(1), false);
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
                let mut options = usvg::Options::default();
                // Pictures count with their own size.
                options.image_href_resolver.resolve_string = Box::new(|_, _| None);
                measure(&writer.xml, &options).unwrap_or_default()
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
        None if &**element.local_name() == "text" => writer.element(element, None, None, 1, true),
        None => {
            writer.xml.push_str("<text>");
            writer.element(element, None, None, 1, true);
            writer.xml.push_str("</text>");
        },
    }
    while let Some(id) = writer.wanted.pop() {
        if writer.ids.insert(id.clone()) &&
            let Some(path) = find(cx, element, &id)
        {
            let main = std::mem::take(&mut writer.xml);
            writer.element(&path, None, None, 1, false);
            let definition = std::mem::replace(&mut writer.xml, main);
            writer
                .xml
                .insert_str(0, &format!("<defs>{definition}</defs>"));
        }
    }
    let options = element.owner_window().image_cache().inline_svg_options();
    measure(&writer.xml, &options)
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

#[allow(clippy::too_many_arguments)]
fn write_style(
    out: &mut String,
    wanted: &mut Vec<String>,
    tag_name: &str,
    style: &ComputedValues,
    parent: Option<&ComputedValues>,
    emitted_font: Option<&ComputedValues>,
    is_root: bool,
    emits_font: bool,
) {
    // Without this, a declaration of the element itself without a semicolon would go on.
    if !out.is_empty() {
        out.push(';');
    }
    let color = style.get_inherited_text().color;
    let parent_color = parent.map(|parent| parent.get_inherited_text().color);
    let omit_root_color = is_root && is_legacy_srgb(color, 0.0, 0.0, 0.0);
    if !omit_root_color && parent_color != Some(color) {
        out.push_str("color:");
        write_css_color(out, color);
        out.push(';');
    }

    let svg = style.get_inherited_svg();
    let parent_svg = parent.map(|parent| parent.get_inherited_svg());
    let zoom = style.effective_zoom;
    let zoom_same = parent.is_none_or(|parent| parent.effective_zoom == zoom);
    // Sanderling: 1-instruction pointer equality on Stylo's shared `InheritedSvg` Arc skips all
    // inherited SVG properties (including fill/stroke when not using `currentcolor` with a
    // changed `color`) on >90% of sibling chart primitives.
    let svg_ptr_eq = parent_svg.is_some_and(|parent| std::ptr::eq(parent, svg));
    let color_changed = parent_color != Some(color);
    if !svg_ptr_eq || color_changed {
        for (name, paint, parent_paint, is_root_default) in [
            (
                "fill",
                &svg.fill,
                parent_svg.map(|svg| &svg.fill),
                matches!(
                    &svg.fill.kind,
                    SVGPaintKind::Color(Color::Absolute(c)) if is_legacy_srgb(*c, 0.0, 0.0, 0.0)
                ),
            ),
            (
                "stroke",
                &svg.stroke,
                parent_svg.map(|svg| &svg.stroke),
                matches!(svg.stroke.kind, SVGPaintKind::None),
            ),
        ] {
            if is_root && is_root_default {
                continue;
            }
            // `currentcolor` is inherited as such.
            let uses_color =
                matches!(&paint.kind, SVGPaintKind::Color(color) if !color.is_absolute());
            if parent_paint != Some(paint) || (uses_color && color_changed) {
                write_css_paint(out, wanted, name, paint, color);
            }
        }
    }

    // Sanderling: compare inherited SVG fields directly against `parent_svg` and omit SVG/usvg
    // defaults on the root `<svg>` (not on `<defs>` elements where `parent == None, depth > 0`).
    let is_inherited = svg_ptr_eq && zoom_same;
    if !is_inherited {
        let should_write = |is_default: bool, same_as_parent: bool| {
            if is_root {
                !is_default
            } else {
                !same_as_parent
            }
        };

        if should_write(
            matches!(svg.fill_opacity, GenericSVGOpacity::Opacity(v) if v == 1.0),
            parent_svg.is_some_and(|p| p.fill_opacity == svg.fill_opacity),
        ) {
            out.push_str("fill-opacity:");
            match svg.fill_opacity {
                GenericSVGOpacity::Opacity(v) => push_f32(out, v),
                _ => _ = svg.fill_opacity.to_css(&mut CssWriter::new(out)),
            }
            out.push(';');
        }

        if should_write(
            svg.fill_rule == FillRule::Nonzero,
            parent_svg.is_some_and(|p| p.fill_rule == svg.fill_rule),
        ) {
            out.push_str(match svg.fill_rule {
                FillRule::Nonzero => "fill-rule:nonzero;",
                FillRule::Evenodd => "fill-rule:evenodd;",
            });
        }

        if should_write(
            matches!(svg.stroke_opacity, GenericSVGOpacity::Opacity(v) if v == 1.0),
            parent_svg.is_some_and(|p| p.stroke_opacity == svg.stroke_opacity),
        ) {
            out.push_str("stroke-opacity:");
            match svg.stroke_opacity {
                GenericSVGOpacity::Opacity(v) => push_f32(out, v),
                _ => _ = svg.stroke_opacity.to_css(&mut CssWriter::new(out)),
            }
            out.push(';');
        }

        if should_write(
            matches!(
                &svg.stroke_width,
                GenericSVGLength::LengthPercentage(l)
                    if l.0.to_length().is_some_and(|len| zoom.unzoom(len.px()) == 1.0)
            ),
            zoom_same && parent_svg.is_some_and(|p| p.stroke_width == svg.stroke_width),
        ) {
            if zoom.is_one() {
                out.push_str("stroke-width:");
                if let GenericSVGLength::LengthPercentage(l) = &svg.stroke_width &&
                    let Some(len) = l.0.to_length()
                {
                    push_f32(out, len.px());
                    out.push_str("px;");
                } else {
                    _ = svg.stroke_width.to_css(&mut CssWriter::new(out));
                    out.push(';');
                }
            } else {
                write_resolved_longhand(out, "stroke-width", style, LonghandId::StrokeWidth);
            }
        }

        if should_write(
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
            svg.stroke_miterlimit.0 == 4.0,
            parent_svg.is_some_and(|p| p.stroke_miterlimit == svg.stroke_miterlimit),
        ) {
            out.push_str("stroke-miterlimit:");
            push_f32(out, svg.stroke_miterlimit.0);
            out.push(';');
        }

        if should_write(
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
            matches!(
                &svg.stroke_dashoffset,
                GenericSVGLength::LengthPercentage(l)
                    if l.to_length().is_some_and(|len| len.px() == 0.0)
            ),
            zoom_same && parent_svg.is_some_and(|p| p.stroke_dashoffset == svg.stroke_dashoffset),
        ) {
            if zoom.is_one() {
                out.push_str("stroke-dashoffset:");
                if let GenericSVGLength::LengthPercentage(l) = &svg.stroke_dashoffset &&
                    let Some(len) = l.to_length()
                {
                    push_f32(out, len.px());
                    out.push_str("px;");
                } else {
                    _ = svg.stroke_dashoffset.to_css(&mut CssWriter::new(out));
                    out.push(';');
                }
            } else {
                write_resolved_longhand(
                    out,
                    "stroke-dashoffset",
                    style,
                    LonghandId::StrokeDashoffset,
                );
            }
        }

        if should_write(
            svg.text_anchor == TextAnchor::Start,
            parent_svg.is_some_and(|p| p.text_anchor == svg.text_anchor),
        ) {
            out.push_str("text-anchor:");
            out.push_str(text_anchor_str(svg.text_anchor));
            out.push(';');
        }

        // Non-attribute-hint inherited SVG properties: emit when different from parent (or when
        // non-default with `parent == None`).
        if parent_svg.map_or(svg.clip_rule != FillRule::Nonzero, |p| {
            p.clip_rule != svg.clip_rule
        }) {
            out.push_str(match svg.clip_rule {
                FillRule::Nonzero => "clip-rule:nonzero;",
                FillRule::Evenodd => "clip-rule:evenodd;",
            });
        }
        if parent_svg.map_or(svg.paint_order.0 != 0, |p| p.paint_order != svg.paint_order) {
            out.push_str("paint-order:");
            _ = svg.paint_order.to_css(&mut CssWriter::new(out));
            out.push(';');
        }
        for (name, marker, parent_marker) in [
            (
                "marker-start",
                &svg.marker_start,
                parent_svg.map(|p| &p.marker_start),
            ),
            (
                "marker-mid",
                &svg.marker_mid,
                parent_svg.map(|p| &p.marker_mid),
            ),
            (
                "marker-end",
                &svg.marker_end,
                parent_svg.map(|p| &p.marker_end),
            ),
        ] {
            if let UrlOrNone::Url(url) = marker &&
                parent_marker != Some(marker)
            {
                if let Some(id) = url_fragment(url) {
                    out.push_str(name);
                    out.push_str(":url(#");
                    out.push_str(&id);
                    out.push_str(");");
                    wanted.push(id.into_owned());
                } else {
                    let start = out.len();
                    out.push_str(name);
                    out.push(':');
                    _ = url.to_css(&mut CssWriter::new(out));
                    out.push(';');
                    want_urls(wanted, &out[start..]);
                }
            }
        }
    }

    if emits_font {
        write_font_diff(out, style, emitted_font);
    }

    // The layout of the page applies the outer element's own ones.
    if is_root {
        return;
    }
    let visibility = style.get_inherited_box().visibility;
    if parent.map_or(visibility != Visibility::Visible, |parent| {
        parent.get_inherited_box().visibility != visibility
    }) {
        out.push_str(match visibility {
            Visibility::Visible => "visibility:visible;",
            Visibility::Hidden => "visibility:hidden;",
            Visibility::Collapse => "visibility:collapse;",
        });
    }
    let effects = style.get_effects();
    let opacity = effects.opacity;
    if opacity != 1.0 {
        out.push_str("opacity:");
        push_f32(out, opacity);
        out.push(';');
    }
    if effects.mix_blend_mode != MixBlendMode::Normal {
        out.push_str("mix-blend-mode:");
        _ = effects.mix_blend_mode.to_css(&mut CssWriter::new(out));
        out.push(';');
    }
    if !effects.filter.0.is_empty() {
        let start = out.len();
        write_resolved_longhand(out, "filter", style, LonghandId::Filter);
        want_urls(wanted, &out[start..]);
    }

    let own_svg = style.get_svg();
    if let ClipPath::Url(url) = &own_svg.clip_path &&
        let Some(id) = url_fragment(url)
    {
        out.push_str("clip-path:url(#");
        out.push_str(&id);
        out.push_str(");");
        wanted.push(id.into_owned());
    }

    // Sanderling: gate element-specific color/opacity checks on the exact SVG elements that use
    // them (`<stop>`, `<feFlood>`/`<feDropShadow>`, `<feDiffuseLighting>`/`<feSpecularLighting>`).
    if tag_name == "stop" {
        let stop_color = own_svg.stop_color.resolve_to_absolute(&color);
        if !is_legacy_srgb(stop_color, 0.0, 0.0, 0.0) {
            out.push_str("stop-color:");
            write_css_color(out, stop_color);
            out.push(';');
        }
        if own_svg.stop_opacity != 1.0 {
            out.push_str("stop-opacity:");
            push_f32(out, own_svg.stop_opacity);
            out.push(';');
        }
    } else if matches!(tag_name, "feFlood" | "feDropShadow") {
        let flood_color = own_svg.flood_color.resolve_to_absolute(&color);
        if !is_legacy_srgb(flood_color, 0.0, 0.0, 0.0) {
            out.push_str("flood-color:");
            write_css_color(out, flood_color);
            out.push(';');
        }
        if own_svg.flood_opacity != 1.0 {
            out.push_str("flood-opacity:");
            push_f32(out, own_svg.flood_opacity);
            out.push(';');
        }
    } else if matches!(tag_name, "feDiffuseLighting" | "feSpecularLighting") {
        let lighting_color = own_svg.lighting_color.resolve_to_absolute(&color);
        if !is_legacy_srgb(lighting_color, 1.0, 1.0, 1.0) {
            out.push_str("lighting-color:");
            write_css_color(out, lighting_color);
            out.push(';');
        }
    }
    if own_svg.vector_effect != VectorEffect::NONE {
        out.push_str("vector-effect:");
        _ = own_svg.vector_effect.to_css(&mut CssWriter::new(out));
        out.push(';');
    }

    if style.get_box().display.is_none() {
        out.push_str("display:none;");
    }
}

/// Sanderling: emit `font-*` and `letter-spacing` diffed against the nearest ancestor that
/// already emitted font properties (pointer-equal `Font` Arc skips all 4 font properties in
/// one instruction), and omit `usvg` defaults (`normal`/`400`/`0`) when no ancestor emitted them.
fn write_font_diff(out: &mut String, style: &ComputedValues, emitted_font: Option<&ComputedValues>) {
    let font = style.get_font();
    let zoom = style.effective_zoom;
    let prev_font = emitted_font.map(|prev| prev.get_font());
    let zoom_same = emitted_font.is_some_and(|prev| prev.effective_zoom == zoom);
    let font_ptr_eq = prev_font.is_some_and(|prev| std::ptr::eq(prev, font)) && zoom_same;

    if !font_ptr_eq {
        if prev_font.is_none_or(|prev| prev.font_family != font.font_family) {
            out.push_str("font-family:");
            _ = font.font_family.to_css(&mut CssWriter::new(out));
            out.push(';');
        }
        let font_size_px = zoom.unzoom(font.font_size.computed_size().px());
        let prev_size_same = emitted_font.is_some_and(|prev| {
            prev.effective_zoom.unzoom(prev.get_font().font_size.computed_size().px()) ==
                font_size_px
        });
        if !prev_size_same {
            out.push_str("font-size:");
            push_f32(out, font_size_px);
            out.push_str("px;");
        }
        if prev_font.map_or(font.font_style != FontStyle::NORMAL, |prev| {
            prev.font_style != font.font_style
        }) {
            out.push_str("font-style:");
            _ = font.font_style.to_css(&mut CssWriter::new(out));
            out.push(';');
        }
        if prev_font.map_or(font.font_weight != FontWeight::NORMAL, |prev| {
            prev.font_weight != font.font_weight
        }) {
            out.push_str("font-weight:");
            _ = font.font_weight.to_css(&mut CssWriter::new(out));
            out.push(';');
        }
    }

    let letter_spacing_px = style
        .get_inherited_text()
        .letter_spacing
        .0
        .to_length()
        .map_or(0.0, |len| zoom.unzoom(len.px()));
    let prev_letter_spacing_px = emitted_font
        .and_then(|prev| {
            prev.get_inherited_text()
                .letter_spacing
                .0
                .to_length()
                .map(|len| prev.effective_zoom.unzoom(len.px()))
        })
        .unwrap_or(0.0);
    if letter_spacing_px != prev_letter_spacing_px {
        out.push_str("letter-spacing:");
        push_f32(out, letter_spacing_px);
        out.push_str("px;");
    }
}

fn write_text_style(out: &mut String, style: Option<&ComputedValues>) {
    if let Some(style) = style {
        write_font_diff(out, style, None);
        out.push_str("text-anchor:");
        out.push_str(text_anchor_str(style.get_inherited_svg().text_anchor));
        out.push(';');
    }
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

fn write_css_paint(
    out: &mut String,
    wanted: &mut Vec<String>,
    name: &str,
    paint: &SVGPaint,
    current_color: AbsoluteColor,
) {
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
                wanted.push(id.into_owned());
            }
        },
        SVGPaintKind::ContextFill | SVGPaintKind::ContextStroke => {},
    }
}

/// Sanderling: emit compact `#rgb` / `#rrggbb` / `#rrggbbaa` hex without `std::fmt`.
/// `usvg`'s `svgtypes::Color` parses `#` hex without the heap `String` allocation and float
/// parses it performs for `rgb(...)`/`rgba(...)`, and stores `(r, g, b, a)` as `u8`.
#[inline]
fn write_css_color(out: &mut String, color: AbsoluteColor) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let srgb = color.into_srgb_legacy();
    let r = (srgb.components.0 * 255.0).round().clamp(0.0, 255.0) as u8;
    let g = (srgb.components.1 * 255.0).round().clamp(0.0, 255.0) as u8;
    let b = (srgb.components.2 * 255.0).round().clamp(0.0, 255.0) as u8;
    let a = (srgb.alpha * 255.0).round().clamp(0.0, 255.0) as u8;
    let mut buf = [0u8; 9];
    buf[0] = b'#';
    let len = if a == 255 {
        if (r >> 4) == (r & 0xf) && (g >> 4) == (g & 0xf) && (b >> 4) == (b & 0xf) {
            buf[1] = HEX[(r & 0xf) as usize];
            buf[2] = HEX[(g & 0xf) as usize];
            buf[3] = HEX[(b & 0xf) as usize];
            4
        } else {
            buf[1] = HEX[(r >> 4) as usize];
            buf[2] = HEX[(r & 0xf) as usize];
            buf[3] = HEX[(g >> 4) as usize];
            buf[4] = HEX[(g & 0xf) as usize];
            buf[5] = HEX[(b >> 4) as usize];
            buf[6] = HEX[(b & 0xf) as usize];
            7
        }
    } else {
        buf[1] = HEX[(r >> 4) as usize];
        buf[2] = HEX[(r & 0xf) as usize];
        buf[3] = HEX[(g >> 4) as usize];
        buf[4] = HEX[(g & 0xf) as usize];
        buf[5] = HEX[(b >> 4) as usize];
        buf[6] = HEX[(b & 0xf) as usize];
        buf[7] = HEX[(a >> 4) as usize];
        buf[8] = HEX[(a & 0xf) as usize];
        9
    };
    if let Ok(s) = std::str::from_utf8(&buf[..len]) {
        out.push_str(s);
    }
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
