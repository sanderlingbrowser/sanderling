/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: how scroll bars look, and where they go in the display list. What they do is in
//! `paint_api::scroll_bars` and in the painter.
//!
//! The bars lie on top of what scrolls and take no room, so there is no layout to do for them. While
//! the mouse is somewhere else, a bar is only a narrow thumb, to hide little of the page.

use euclid::{Box2D, SideOffsets2D};
use paint_api::display_list::{ScrollType, ScrollableNodeInfo, SpatialTreeNodeInfo};
use paint_api::scroll_bars::{PartColors, ScrollBar, color_key, thumb_key};
use script::layout_dom::ServoLayoutNode;
use servo_arc::Arc as ServoArc;
use servo_base::id::ScrollTreeNodeId;
use smallvec::{SmallVec, smallvec};
use style::color::AbsoluteColor;
use style::computed_values::background_clip::single_value::T as BackgroundClip;
use style::computed_values::direction::T as Direction;
use style::computed_values::pointer_events::T as PointerEvents;
use style::context::SharedStyleContext;
use style::dom::OpaqueNode;
use style::properties::ComputedValues;
use style::selector_parser::{NonTSPseudoClass, PseudoElement};
use style::values::computed::{BorderStyle, Image, ScrollbarWidth, Size};
use style::values::generics::ui::ScrollbarColor;
use webrender_api::units::{LayoutPoint, LayoutRect, LayoutSideOffsets, LayoutSize};
use webrender_api::{
    self as wr, BorderRadius, ClipChainId, ClipMode, ColorF, CommonItemProperties,
    ComplexClipRegion, MixBlendMode, PrimitiveFlags, PropertyBinding, RasterSpace,
    ReferenceFrameKind, SpatialId, StackingContextFlags, TransformStyle,
};

use super::{DisplayListBuilder, offset_radii, rgba};

/// How wide the area is that belongs to a bar, in CSS pixels.
const WIDTH: f32 = 12.0;
const THIN_WIDTH: f32 = 8.0;
/// How wide the thumb is while the mouse is somewhere else.
const RESTING_WIDTH: f32 = 4.0;
/// The room between the thumb and the edge.
const GAP: f32 = 2.0;
/// The smallest thumb that is easy to catch.
const SHORTEST_THUMB: f32 = 28.0;
/// Where there is less room than this along a bar, it would only be in the way.
const SHORTEST_BAR: f32 = 20.0;
/// A page can ask for any width.
const WIDEST: f32 = 64.0;

/// Between black and white, so that it can be seen on light and on dark pages.
const GRAY: f32 = 0.5;

const fn gray(alpha: f32) -> ColorF {
    ColorF {
        r: GRAY,
        g: GRAY,
        b: GRAY,
        a: alpha,
    }
}

/// Finds what pages say about their scroll bars.
pub(crate) struct ScrollBarStyles<'a> {
    pub context: SharedStyleContext<'a>,
    /// The style of the root element, whose `scrollbar-color` and `scrollbar-width` count for the
    /// page.
    pub root_style: ServoArc<ComputedValues>,
    /// The elements whose `::-webkit-scrollbar` counts for the page: `<body>` before the root.
    pub root_nodes: Vec<OpaqueNode>,
}

/// A thing to paint: a rectangle, how round it is, its colors, and whether it moves with the thumb.
struct Part {
    rect: LayoutRect,
    radii: BorderRadius,
    colors: PartColors,
    is_thumb: bool,
}

/// How the page wants a bar.
struct Look {
    width: f32,
    track: PartColors,
    thumb: Thumb,
}

enum Thumb {
    /// Ours, in these colors.
    Usual(PartColors),
    /// The colors of the border and of the inside.
    Styled {
        style: ServoArc<ComputedValues>,
        border: PartColors,
        inside: PartColors,
    },
}

impl ScrollBarStyles<'_> {
    fn part(
        &self,
        nodes: &[OpaqueNode],
        part: PseudoElement,
        is_vertical: bool,
        is_hovered: bool,
        is_active: bool,
    ) -> Option<ServoArc<ComputedValues>> {
        let is_in_state = |state: &NonTSPseudoClass| match state {
            NonTSPseudoClass::Vertical => is_vertical,
            NonTSPseudoClass::Horizontal => !is_vertical,
            NonTSPseudoClass::Hover => is_hovered,
            NonTSPseudoClass::Active => is_active,
            _ => false,
        };
        nodes.iter().find_map(|node| {
            // SAFETY: display lists are made at the end of a reflow. The fragments, and the tags in
            // them, are then those of the elements that are in the document.
            #[expect(unsafe_code)]
            let node = unsafe { ServoLayoutNode::from_opaque(*node) };
            node.scroll_bar_part_style(&self.context, part, &is_in_state)
        })
    }

    /// Returns `None` if there is to be no bar.
    fn look(
        &self,
        style: &ComputedValues,
        nodes: &[OpaqueNode],
        is_vertical: bool,
    ) -> Option<Look> {
        let width = match style.get_ui().scrollbar_width {
            ScrollbarWidth::None => return None,
            ScrollbarWidth::Thin => THIN_WIDTH,
            ScrollbarWidth::Auto => WIDTH,
        };
        let clear = ColorF::TRANSPARENT;
        if let ScrollbarColor::Colors { thumb, track } = &style.get_inherited_ui().scrollbar_color {
            let thumb = rgba(style.resolve_color(thumb));
            let track = rgba(style.resolve_color(track));
            return Some(Look {
                width,
                track: [clear, track, track],
                thumb: Thumb::Usual([thumb; 3]),
            });
        }
        let usual = Look {
            width,
            track: [clear, gray(0.15), gray(0.15)],
            thumb: Thumb::Usual([gray(0.6), gray(0.8), gray(1.0)]),
        };
        // As in Chromium, the standard properties count more.
        if style.get_ui().scrollbar_width != ScrollbarWidth::Auto {
            return Some(usual);
        }

        let part = |part, is_hovered, is_active| {
            self.part(nodes, part, is_vertical, is_hovered, is_active)
        };
        let Some(bar) = part(PseudoElement::WebkitScrollbar, false, false) else {
            return Some(usual);
        };
        if bar.get_box().display.is_none() {
            return None;
        }
        let position = bar.get_position();
        let width = match if is_vertical {
            &position.width
        } else {
            &position.height
        } {
            Size::LengthPercentage(width) => width.0.to_length().map_or(WIDTH, |width| width.px()),
            _ => WIDTH,
        };
        if width <= 0.0 {
            return None;
        }

        // Without a style, there is no thumb to see. Many pages hide their bars like this.
        let resting = part(PseudoElement::WebkitScrollbarThumb, false, false)?;
        if resting.get_box().display.is_none() {
            return None;
        }
        let hovered = part(PseudoElement::WebkitScrollbarThumb, true, false);
        let pressed = part(PseudoElement::WebkitScrollbarThumb, true, true);
        let styles = [
            &resting,
            hovered.as_ref().unwrap_or(&resting),
            pressed.as_ref().unwrap_or(&resting),
        ];
        let inside = styles.map(|style| thumb_color(style));
        let has_border = border_widths(&resting) != LayoutSideOffsets::zero();
        let border = styles.map(|style| {
            if !has_border {
                return clear;
            }
            let color = &style.get_border().border_top_color;
            rgba(style.resolve_color(color))
        });
        if inside.iter().chain(&border).all(|color| color.a == 0.0) {
            return None;
        }

        let track = part(PseudoElement::WebkitScrollbarTrack, false, false)
            .map(|style| background_color(&style))
            .filter(|color| color.a > 0.0)
            .unwrap_or_else(|| background_color(&bar));
        Some(Look {
            width: width.min(WIDEST),
            // In Chromium, such a bar has room of its own. Here its track would hide what is below.
            track: [clear, track, track],
            thumb: Thumb::Styled {
                style: resting,
                border,
                inside,
            },
        })
    }
}

/// How wide the borders are, where they have a style.
fn border_widths(style: &ComputedValues) -> LayoutSideOffsets {
    let edges = style.get_border();
    let width = |line: BorderStyle, width: f32| if line.none_or_hidden() { 0.0 } else { width };
    SideOffsets2D::new(
        width(edges.border_top_style, edges.border_top_width.0.to_f32_px()),
        width(
            edges.border_right_style,
            edges.border_right_width.0.to_f32_px(),
        ),
        width(
            edges.border_bottom_style,
            edges.border_bottom_width.0.to_f32_px(),
        ),
        width(
            edges.border_left_style,
            edges.border_left_width.0.to_f32_px(),
        ),
    )
}

fn background_color(style: &ComputedValues) -> ColorF {
    let color: AbsoluteColor = style.resolve_color(&style.get_background().background_color);
    rgba(color)
}

fn thumb_color(style: &ComputedValues) -> ColorF {
    let color = background_color(style);
    let has_image = style
        .get_background()
        .background_image
        .0
        .iter()
        .any(|image| !matches!(image, Image::None));
    // Gradients are not drawn, but the thumb has to be seen.
    if color.a == 0.0 && has_image {
        gray(0.8)
    } else {
        color
    }
}

/// Along a bar or across it, as a rectangle.
fn rect_from(is_vertical: bool, along: (f32, f32), across: (f32, f32)) -> LayoutRect {
    let (x, y) = if is_vertical {
        (across, along)
    } else {
        (along, across)
    };
    Box2D::new(LayoutPoint::new(x.0, y.0), LayoutPoint::new(x.1, y.1))
}

impl Look {
    fn parts(
        &self,
        area: LayoutRect,
        is_vertical: bool,
        is_left: bool,
        thumb: (f32, f32),
    ) -> SmallVec<[Part; 5]> {
        let mut parts: SmallVec<[Part; 5]> = smallvec![Part {
            rect: area,
            radii: BorderRadius::zero(),
            colors: self.track,
            is_thumb: false,
        }];
        let (start, end) = if is_vertical {
            (area.min.x, area.max.x)
        } else {
            (area.min.y, area.max.y)
        };
        match &self.thumb {
            Thumb::Usual([resting, hovered, pressed]) => {
                let clear = ColorF::TRANSPARENT;
                let widest = end - start - 2.0 * GAP;
                let across = |width: f32| {
                    if is_left {
                        (start + GAP, start + GAP + width)
                    } else {
                        (end - GAP - width, end - GAP)
                    }
                };
                // Rectangles instead of a round one, as nobody sees the difference. The first page
                // that scrolls would otherwise wait for a shader that only the thumb needs, which
                // took 0.3 seconds on Linux.
                let narrow = across(RESTING_WIDTH.min(widest));
                let inner = (narrow.0 + 1.0, narrow.1 - 1.0);
                for (along, across) in [
                    ((thumb.0, thumb.0 + 1.0), inner),
                    ((thumb.0 + 1.0, thumb.1 - 1.0), narrow),
                    ((thumb.1 - 1.0, thumb.1), inner),
                ] {
                    parts.push(Part {
                        rect: rect_from(is_vertical, along, across),
                        radii: BorderRadius::zero(),
                        colors: [*resting, clear, clear],
                        is_thumb: true,
                    });
                }
                parts.push(Part {
                    rect: rect_from(is_vertical, thumb, across(widest)),
                    radii: BorderRadius::uniform(widest / 2.0),
                    colors: [clear, *hovered, *pressed],
                    is_thumb: true,
                });
            },
            Thumb::Styled {
                style,
                border,
                inside,
            } => {
                let rect = rect_from(is_vertical, thumb, (start, end));
                let widths = border_widths(style);
                let padding = style.get_padding();
                let padding: LayoutSideOffsets = SideOffsets2D::new(
                    padding
                        .padding_top
                        .0
                        .to_length()
                        .map_or(0.0, |side| side.px()),
                    padding
                        .padding_right
                        .0
                        .to_length()
                        .map_or(0.0, |side| side.px()),
                    padding
                        .padding_bottom
                        .0
                        .to_length()
                        .map_or(0.0, |side| side.px()),
                    padding
                        .padding_left
                        .0
                        .to_length()
                        .map_or(0.0, |side| side.px()),
                );
                let radii = thumb_radii(style, rect.size());
                let is_border_seen = border.iter().any(|color| color.a > 0.0);
                let clip = style.get_background().background_clip.0.first();
                let inset = match clip {
                    Some(BackgroundClip::ContentBox) => widths + padding,
                    Some(BackgroundClip::PaddingBox) => widths,
                    _ if is_border_seen => widths,
                    _ => LayoutSideOffsets::zero(),
                };
                if is_border_seen {
                    parts.push(Part {
                        rect,
                        radii,
                        colors: *border,
                        is_thumb: true,
                    });
                }
                parts.push(Part {
                    rect: rect.inner_box(inset),
                    radii: offset_radii(radii, -inset),
                    colors: *inside,
                    is_thumb: true,
                });
            },
        }
        parts.retain(|part| !part.rect.is_empty() && part.colors.iter().any(|color| color.a > 0.0));
        parts
    }
}

fn thumb_radii(style: &ComputedValues, size: LayoutSize) -> BorderRadius {
    let edges = style.get_border();
    let corner = |radius: &style::values::computed::BorderCornerRadius| {
        let of = |radius: &style::values::computed::NonNegativeLengthPercentage, side: f32| {
            let side = style::values::computed::Length::new(side);
            radius.0.resolve(side).px()
        };
        LayoutSize::new(
            of(&radius.0.width, size.width),
            of(&radius.0.height, size.height),
        )
    };
    let mut radii = BorderRadius {
        top_left: corner(&edges.border_top_left_radius),
        top_right: corner(&edges.border_top_right_radius),
        bottom_left: corner(&edges.border_bottom_left_radius),
        bottom_right: corner(&edges.border_bottom_right_radius),
    };
    // <https://drafts.csswg.org/css-backgrounds/#corner-overlap>
    let fit = |side: f32, sum: f32| if sum > side { side / sum } else { 1.0 };
    let scale = fit(size.width, radii.top_left.width + radii.top_right.width)
        .min(fit(
            size.width,
            radii.bottom_left.width + radii.bottom_right.width,
        ))
        .min(fit(
            size.height,
            radii.top_left.height + radii.bottom_left.height,
        ))
        .min(fit(
            size.height,
            radii.top_right.height + radii.bottom_right.height,
        ));
    for corner in [
        &mut radii.top_left,
        &mut radii.top_right,
        &mut radii.bottom_left,
        &mut radii.bottom_right,
    ] {
        *corner *= scale;
    }
    radii
}

/// In which directions the user can scroll this.
pub(super) fn scrollable_axes(info: &ScrollableNodeInfo) -> (bool, bool) {
    let (min, max) = ScrollableNodeInfo::scroll_range_of(&info.content_rect, &info.clip_rect);
    let sensitivity = &info.scroll_sensitivity;
    (
        sensitivity.x.contains(ScrollType::InputEvents) && max.x - min.x >= 1.0,
        sensitivity.y.contains(ScrollType::InputEvents) && max.y - min.y >= 1.0,
    )
}

/// What bars belong to.
pub(super) struct Scroller<'a> {
    pub node: ScrollTreeNodeId,
    /// What clips the bars, but not what scrolls below them.
    pub clip: ClipChainId,
    /// How round its corners are. The bars end before them.
    pub corner: f32,
    pub style: &'a ComputedValues,
    pub elements: &'a [OpaqueNode],
    pub is_page: bool,
}

impl DisplayListBuilder<'_> {
    pub(super) fn scroll_node_info(&self, node: ScrollTreeNodeId) -> Option<&ScrollableNodeInfo> {
        match &self.paint_info.scroll_tree.get_node(node).info {
            SpatialTreeNodeInfo::Scroll(info) => Some(info),
            _ => None,
        }
    }

    pub(super) fn push_page_scroll_bars(&mut self) {
        // Nothing can be scrolled on paper.
        if self.paint_info.viewport_details.is_paper {
            return;
        }
        let styles = self.scroll_bar_styles;
        self.push_scroll_bars(Scroller {
            node: self.paint_info.root_scroll_node_id,
            clip: ClipChainId::INVALID,
            corner: 0.0,
            style: &styles.root_style,
            elements: &styles.root_nodes,
            is_page: true,
        });
    }

    pub(super) fn push_scroll_bars(&mut self, scroller: Scroller<'_>) {
        let Some(info) = self.scroll_node_info(scroller.node) else {
            return;
        };
        let (horizontal, vertical) = scrollable_axes(info);
        let shown = info.clip_rect;
        let content = info.content_rect;
        let external_id = info.external_id;
        let Some(parent) = self.paint_info.scroll_tree.get_node(scroller.node).parent else {
            return;
        };
        let parent_spatial_id = self.spatial_id(parent);

        let styles = self.scroll_bar_styles;
        let look = |is_wanted: bool, is_vertical| {
            is_wanted
                .then(|| styles.look(scroller.style, scroller.elements, is_vertical))
                .flatten()
        };
        let looks = [look(vertical, true), look(horizontal, false)];
        // Where both would be, there is neither.
        let widths =
            [&looks[0], &looks[1]].map(|look| look.as_ref().map_or(0.0, |look| look.width));
        let is_left =
            !scroller.is_page && scroller.style.get_inherited_box().direction == Direction::Rtl;

        for (look, is_vertical) in looks.into_iter().zip([true, false]) {
            let Some(look) = look else {
                continue;
            };
            let other_width = if is_vertical { widths[1] } else { widths[0] };
            let corner = scroller.corner / 2.0;
            let (area, shown_length, content_length) = if is_vertical {
                let x = if is_left {
                    (shown.min.x, shown.min.x + look.width)
                } else {
                    (shown.max.x - look.width, shown.max.x)
                };
                let y = (shown.min.y + corner, shown.max.y - corner.max(other_width));
                (rect_from(true, y, x), shown.height(), content.height())
            } else {
                let mut x = (shown.min.x + corner, shown.max.x - corner);
                if is_left {
                    x.0 = shown.min.x + corner.max(other_width);
                } else {
                    x.1 = shown.max.x - corner.max(other_width);
                }
                let y = (shown.max.y - look.width, shown.max.y);
                (rect_from(false, x, y), shown.width(), content.width())
            };
            let gap = if matches!(look.thumb, Thumb::Usual(..)) {
                GAP
            } else {
                0.0
            };
            let (track_start, length, room_across) = if is_vertical {
                (area.min.y + gap, area.height(), shown.width())
            } else {
                (area.min.x + gap, area.width(), shown.height())
            };
            // In something very small, a bar would hide what it is for.
            if !(length >= SHORTEST_BAR && room_across >= 2.0 * look.width) {
                continue;
            }
            let track_length = length - 2.0 * gap;
            // The content can be smaller than this if it lies partly outside.
            let share = (shown_length / content_length.max(shown_length + 1.0)).clamp(0.0, 1.0);
            let shortest = SHORTEST_THUMB.min(track_length / 2.0);
            let thumb_length = (track_length * share).max(shortest);

            let mut bar = ScrollBar {
                scroll_node: scroller.node,
                is_vertical,
                area,
                track_start,
                track_length,
                thumb_length,
                colors: Vec::new(),
                first_color: self
                    .paint_info
                    .scroll_bars
                    .last()
                    .map_or(0, |bar| bar.first_color + bar.colors.len()),
            };
            let index = self.paint_info.scroll_bars.len();
            let page = self.paint_info.pipeline_id.into();
            let Some(thumb_key) = thumb_key(page, index) else {
                return;
            };

            let thumb = (track_start, track_start + thumb_length);
            let parts = look.parts(area, is_vertical, is_left, thumb);
            if color_key(page, bar.first_color + parts.len()).is_none() {
                return;
            }
            bar.colors = parts.iter().map(|part| part.colors).collect();

            // What scrolls together is painted once and then only moved. For the bar of the page,
            // that needs a layer of its own.
            if scroller.is_page {
                self.wr().push_stacking_context(
                    parent_spatial_id,
                    PrimitiveFlags::IS_SCROLLBAR_CONTAINER | PrimitiveFlags::default(),
                    None,
                    TransformStyle::Flat,
                    MixBlendMode::Normal,
                    &[],
                    &[],
                    RasterSpace::Screen,
                    StackingContextFlags::empty(),
                    None,
                );
            }
            let transform = bar.thumb_transform(&self.paint_info.scroll_tree);
            let thumb_spatial_id = self.wr().push_reference_frame(
                LayoutPoint::zero(),
                parent_spatial_id,
                TransformStyle::Flat,
                PropertyBinding::Binding(thumb_key, transform),
                ReferenceFrameKind::Transform {
                    is_2d_scale_translation: true,
                    should_snap: true,
                    paired_with_perspective: false,
                },
            );
            self.wr().pop_reference_frame();

            for (number, part) in parts.iter().enumerate() {
                let spatial_id = if part.is_thumb {
                    thumb_spatial_id
                } else {
                    parent_spatial_id
                };
                let key = color_key(page, bar.first_color + number).expect("Checked above");
                self.push_scroll_bar_part(part, spatial_id, scroller.clip, key);
            }

            if scroller.style.get_inherited_ui().pointer_events != PointerEvents::None &&
                let Ok(number) = u16::try_from(index + 1)
            {
                self.wr().push_hit_test(
                    area,
                    scroller.clip,
                    parent_spatial_id,
                    PrimitiveFlags::default(),
                    (external_id.0, number),
                );
                let origin = self.paint_info.scroll_tree.reference_frame_offset(parent);
                let on_page = self
                    .paint_info
                    .scroll_tree
                    .cumulative_node_to_root_transform(parent)
                    .to_transform()
                    .outer_transformed_box2d(&area.translate(origin.to_vector()));
                self.covered_bars.extend(on_page);
            }
            if scroller.is_page {
                self.wr().pop_stacking_context();
            }
            self.paint_info.scroll_bars.push(bar);
        }
    }

    fn push_scroll_bar_part(
        &mut self,
        part: &Part,
        spatial_id: SpatialId,
        clip: ClipChainId,
        key: wr::PropertyBindingKey<ColorF>,
    ) {
        let mut clip_chain_id = clip;
        if !part.radii.is_zero() {
            let rounded = self.wr().define_clip_rounded_rect(
                spatial_id,
                ComplexClipRegion {
                    rect: part.rect,
                    radii: part.radii,
                    mode: ClipMode::Clip,
                },
            );
            let parent = (clip != ClipChainId::INVALID).then_some(clip);
            clip_chain_id = self.wr().define_clip_chain(parent, [rounded]);
        }
        let common = CommonItemProperties {
            clip_rect: part.rect,
            clip_chain_id,
            spatial_id,
            flags: PrimitiveFlags::default(),
        };
        self.wr().push_rect_with_animation(
            &common,
            part.rect,
            PropertyBinding::Binding(key, part.colors[0]),
        );
    }
}
