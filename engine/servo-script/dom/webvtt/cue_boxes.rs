/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: where the cues of WebVTT go on the video.
//!
//! Each cue that shows is a `.cue` in the shadow tree of the video, which reaches from the line
//! where the cue begins to the end of the video, with a `.cue-box` for what is in the cue. The
//! place is given in percent and in lines (`--line` in `media-controls.css`), so it stays right
//! when the video gets another size. What is `top` and `left` here depends on the writing mode.

use euclid::default::Rect;
use html5ever::local_name;
use js::context::JSContext;
use style::attr::AttrValue;
use style::selector_parser::PseudoElement;

use crate::dom::bindings::codegen::Bindings::ElementBinding::ElementMethods;
use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::codegen::Bindings::VTTCueBinding::{
    AlignSetting, DirectionSetting, LineAlignSetting, LineAndPositionSetting, PositionAlignSetting,
    VTTCueMethods,
};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::element::Element;
use crate::dom::html::htmlmediaelement::HTMLMediaElement;
use crate::dom::node::iterators::ShadowIncluding;
use crate::dom::node::node::{Node, NodeTraits};
use crate::dom::texttrackcue::TextTrackCue;
use crate::dom::vttregion::VTTRegion;
use crate::dom::webvtt::vttcue::VTTCue;

/// How much of the smaller side of the video a line takes, as `--line` in `media-controls.css`.
const LINE: f32 = 0.0625;
/// A cue that finds no free place within so many lines stays where it is.
const MOST_LINES: i32 = 16;

fn create(
    cx: &mut JSContext,
    media_element: &HTMLMediaElement,
    class: &'static str,
    style: String,
) -> DomRoot<Element> {
    let element = media_element.owner_document().create_element(cx, "div");
    element.SetClassName(cx, DOMString::from_static(class));
    set_style(cx, &element, style);
    element
}

fn set_style(cx: &mut JSContext, element: &Element, style: String) {
    element.set_attribute(cx, &local_name!("style"), AttrValue::String(style));
}

fn append(cx: &mut JSContext, parent: &Element, child: &Element) {
    let _ = parent.upcast::<Node>().AppendChild(cx, child.upcast());
}

/// Where a cue begins in its line and how much of it it takes, in percent.
/// <https://w3c.github.io/webvtt/#apply-webvtt-cue-settings>
fn place_in_line(cue: &VTTCue) -> (f64, f64) {
    let align = cue.Align();
    // <https://w3c.github.io/webvtt/#cue-computed-position>
    let position = match cue.Position() {
        LineAndPositionSetting::Double(position) => *position,
        _ => match align {
            AlignSetting::Left | AlignSetting::Start => 0.,
            AlignSetting::Right | AlignSetting::End => 100.,
            AlignSetting::Center => 50.,
        },
    };
    // <https://w3c.github.io/webvtt/#cue-computed-position-alignment>
    let position_align = match (cue.PositionAlign(), align) {
        (PositionAlignSetting::Auto, AlignSetting::Left | AlignSetting::Start) => {
            PositionAlignSetting::Line_left
        },
        (PositionAlignSetting::Auto, AlignSetting::Right | AlignSetting::End) => {
            PositionAlignSetting::Line_right
        },
        (PositionAlignSetting::Auto, AlignSetting::Center) => PositionAlignSetting::Center,
        (align, _) => align,
    };
    let most = match position_align {
        PositionAlignSetting::Line_left => 100. - position,
        PositionAlignSetting::Line_right => position,
        _ => 2. * position.min(100. - position),
    };
    let size = cue.Size().min(most);
    let start = match position_align {
        PositionAlignSetting::Line_left => position,
        PositionAlignSetting::Line_right => position - size,
        _ => position - size / 2.,
    };
    (start, size)
}

/// Where the cue begins, counted from the first line, as a length of CSS.
fn offset(cue: &VTTCue) -> String {
    let line = match cue.Line() {
        LineAndPositionSetting::Double(line) => Some(*line),
        _ => None,
    };
    match (cue.SnapToLines(), line) {
        // Cues of other tracks are kept apart later.
        (true, None) => "calc(100% - var(--line))".to_owned(),
        (true, Some(line)) if line < 0. => {
            format!("calc(100% - {} * var(--line))", -line.floor())
        },
        (true, Some(line)) => format!("calc({} * var(--line))", line.floor()),
        (false, line) => format!("{}%", line.unwrap_or(100.).clamp(0., 100.)),
    }
}

/// Step 14 of
/// <https://w3c.github.io/webvtt/#rules-for-updating-the-display-of-webvtt-text-tracks>
pub(super) fn show(
    cx: &mut JSContext,
    media_element: &HTMLMediaElement,
    container: &Element,
    cue: &VTTCue,
) {
    let align = match cue.Align() {
        AlignSetting::Start => "start",
        AlignSetting::Center => "center",
        AlignSetting::End => "end",
        AlignSetting::Left => "left",
        AlignSetting::Right => "right",
    };
    let (start, size) = place_in_line(cue);
    let mut in_line = format!("text-align: {align}; margin-inline-start: {start}%; inline-size: {size}%;");

    let content = cue.GetCueAsHTML(cx);
    let text = media_element.owner_document().create_element(cx, "span");
    text.SetClassName(cx, DOMString::from_static("cue-text"));
    let _ = text.upcast::<Node>().AppendChild(cx, content.upcast());

    let shown = if let Some(region) = cue.GetRegion() {
        let cue_box = create(cx, media_element, "cue-box", in_line);
        append(cx, &cue_box, &text);
        let region_box = region_box(cx, media_element, container, &region);
        append(cx, &region_box, &cue_box);
        cue_box
    } else {
        let mode = match cue.Vertical() {
            DirectionSetting::_empty => "horizontal-tb",
            DirectionSetting::Rl => "vertical-rl",
            DirectionSetting::Lr => "vertical-lr",
        };
        let offset = offset(cue);
        let place = match cue.LineAlign() {
            LineAlignSetting::Start => format!("--offset: {offset};"),
            LineAlignSetting::Center => {
                let half = match cue.Vertical() {
                    DirectionSetting::_empty => "0 -50%",
                    DirectionSetting::Rl => "50% 0",
                    DirectionSetting::Lr => "-50% 0",
                };
                in_line.push_str(&format!(" translate: {half};"));
                format!("--offset: {offset};")
            },
            LineAlignSetting::End => {
                format!("inset-block-end: calc(100% - {offset}); justify-content: flex-end;")
            },
        };
        let whole = create(cx, media_element, "cue", format!("writing-mode: {mode}; {place}"));
        let cue_box = create(cx, media_element, "cue-box", in_line);
        append(cx, &cue_box, &text);
        append(cx, &whole, &cue_box);
        append(cx, container, &whole);
        whole
    };
    // Pages can name the text with `::cue`. What is in it stays within reach of the styles that the
    // file brings along.
    let node = text.upcast::<Node>();
    node.mark_in_ua_widget();
    node.set_implemented_pseudo_element(PseudoElement::Cue);
    cue.upcast::<TextTrackCue>()
        .set_display_state(Some(shown.upcast()));
}

/// <https://w3c.github.io/webvtt/#processing-webvtt-region>
fn region_box(
    cx: &mut JSContext,
    media_element: &HTMLMediaElement,
    container: &Element,
    region: &VTTRegion,
) -> DomRoot<Element> {
    if let Some(shown) = region.shown()
        && shown.upcast::<Node>().GetParentNode().as_deref() == Some(container.upcast())
    {
        return shown;
    }
    let shown = create(cx, media_element, "cue-region", region.style());
    append(cx, container, &shown);
    region.set_shown(&shown);
    shown
}

/// Moves cues by whole lines until no two are at the same place. The first one keeps its place, as
/// in <https://w3c.github.io/webvtt/#apply-webvtt-cue-settings>.
pub(super) fn keep_apart(cx: &mut JSContext, container: &Element) {
    let cues: Vec<DomRoot<Element>> = container
        .upcast::<Node>()
        .children()
        .filter_map(DomRoot::downcast::<Element>)
        .collect();
    if cues.len() < 2 {
        return;
    }
    let area = place(cx, container);
    let line = area.size.width.min(area.size.height) * LINE;
    if line < 1. {
        return;
    }
    let mut taken: Vec<Rect<f32>> = Vec::new();
    for cue in cues {
        let cue_box = (cue.upcast::<Node>().GetFirstChild()).and_then(DomRoot::downcast::<Element>);
        let (false, Some(cue_box)) = (is_region(&cue), cue_box) else {
            taken.push(place(cx, &cue));
            continue;
        };
        let now = place(cx, &cue_box);
        let style = style(&cue_box);
        let lines = match style.contains(MOVED) {
            true => 0,
            false => free_lines(&now, &taken, &area, line, &self::style(&cue)),
        };
        if lines == 0 {
            taken.push(now);
        } else {
            set_style(cx, &cue_box, format!("{style} {MOVED} {lines};"));
            taken.push(place(cx, &cue_box));
        }
    }
}

const MOVED: &str = "--moved:";

fn is_region(cue: &Element) -> bool {
    *cue.ClassName().str() == *"cue-region"
}

fn style(element: &Element) -> String {
    element.get_string_attribute(&local_name!("style")).into()
}

fn place(cx: &mut JSContext, element: &Element) -> Rect<f32> {
    let place = element.upcast::<Node>().border_box(cx).unwrap_or_default();
    Rect::new(
        euclid::default::Point2D::new(place.origin.x.to_f32_px(), place.origin.y.to_f32_px()),
        euclid::default::Size2D::new(place.size.width.to_f32_px(), place.size.height.to_f32_px()),
    )
}

/// By how many lines a cue has to move to cover no other, or 0 if there is no such place. Those
/// that are placed from the end of the video look for it nearer to the beginning first.
fn free_lines(now: &Rect<f32>, taken: &[Rect<f32>], area: &Rect<f32>, line: f32, style: &str) -> i32 {
    // Lines that only touch do not count.
    let is_free = |place: &Rect<f32>| {
        let inner = place.inflate(-1., -1.);
        !taken.iter().any(|other| other.intersects(&inner))
    };
    if is_free(now) {
        return 0;
    }
    let forward = match style {
        style if style.contains("vertical-rl") => (-line, 0.),
        style if style.contains("vertical-lr") => (line, 0.),
        _ => (0., line),
    };
    let first = match style.contains("calc(100% - ") || style.contains("100%;") {
        true => -1,
        false => 1,
    };
    for direction in [first, -first] {
        for lines in 1..=MOST_LINES {
            let lines = lines * direction;
            let by = (forward.0 * lines as f32, forward.1 * lines as f32);
            let place = now.translate(by.into());
            if !area.inflate(1., 1.).contains_rect(&place) {
                break;
            }
            if is_free(&place) {
                return lines;
            }
        }
    }
    0
}
