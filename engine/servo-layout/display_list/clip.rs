/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::LazyCell;

use app_units::Au;
use layout_api::ClipPaths;
use malloc_size_of_derive::MallocSizeOf;
use rustc_hash::FxHashSet;
use servo_base::id::ScrollTreeNodeId;
use style::values::computed::basic_shape::{BasicShape, ClipPath, ShapeOutside};
use style::values::computed::position::Position;
use style::values::computed::url::ComputedUrl;
use style::values::computed::{Length, LengthPercentage};
use style::values::generics::basic_shape::{GenericShapeRadius, ShapeBox, ShapeGeometryBox};
use style::values::generics::position::GenericPositionOrAuto;
use webrender_api::BorderRadius;
use webrender_api::units::{LayoutPoint, LayoutRect, LayoutSideOffsets, LayoutSize};

use super::masks::MaskedBox;
use super::{BuilderForBoxFragment, compute_margin_box_radius};
use crate::fragment_tree::{BoxFragment, BoxFragmentWithStyle};
use crate::display_list::ToWebRender;
use crate::geom::PhysicalPoint;
use crate::shapes::Outline;

/// An identifier for a clip used during StackingContextTree construction. This is a simple index in
/// a [`ClipStore`]s vector of clips.
#[derive(Clone, Copy, Debug, Eq, Hash, MallocSizeOf, PartialEq)]
pub(crate) struct ClipId(pub usize);

impl ClipId {
    /// Equivalent to [`ClipChainId::INVALID`]. This means "no clip."
    pub(crate) const INVALID: ClipId = ClipId(usize::MAX);
}

impl Default for ClipId {
    fn default() -> Self {
        Self::INVALID
    }
}

/// All the information needed to create a clip on a WebRender display list. These are created at
/// two times: during `StackingContextTree` creation and during WebRender display list construction.
/// Only the former are stored in a [`ClipStore`].
#[derive(Clone, MallocSizeOf)]
pub(crate) struct Clip {
    pub id: ClipId,
    pub radii: BorderRadius,
    pub rect: LayoutRect,
    pub parent_scroll_node_id: ScrollTreeNodeId,
    pub parent_clip_id: ClipId,
    /// Sanderling: the box whose mask this is. The rest then only counts for hit testing, on
    /// which masks have no effect.
    pub mask: Option<MaskedBox>,
    /// Sanderling: a shape within `rect` that this cuts to, for `clip-path`.
    pub outline: Option<Outline>,
}

impl Clip {
    /// Sanderling: whether the painter would get the same for both.
    pub(crate) fn is_same(&self, other: &Self) -> bool {
        self.id == other.id &&
            self.radii == other.radii &&
            self.rect == other.rect &&
            self.parent_scroll_node_id == other.parent_scroll_node_id &&
            self.parent_clip_id == other.parent_clip_id &&
            self.outline == other.outline &&
            match (&self.mask, &other.mask) {
                (None, None) => true,
                (Some(mask), Some(other)) => mask.is_same(other),
                _ => false,
            }
    }
}

/// A simple vector of [`Clip`] that is built during `StackingContextTree` construction.
/// These are later turned into WebRender clips and clip chains during WebRender display
/// list construction.
#[derive(Clone, Default, MallocSizeOf)]
pub(crate) struct StackingContextTreeClipStore {
    pub(crate) clips: Vec<Clip>,
    /// Sanderling: the outlines of the `<clipPath>` elements that the script thread has looked at.
    #[ignore_malloc_size_of = "Shared with the layout"]
    pub(crate) clip_paths: ClipPaths,
    /// The ids of those that are used.
    pub(crate) wanted_clip_paths: FxHashSet<String>,
}

impl StackingContextTreeClipStore {
    pub(super) fn get(&self, clip_id: ClipId) -> &Clip {
        &self.clips[clip_id.0]
    }

    pub(crate) fn add(
        &mut self,
        radii: webrender_api::BorderRadius,
        rect: LayoutRect,
        parent_scroll_node_id: ScrollTreeNodeId,
        parent_clip_id: ClipId,
    ) -> ClipId {
        let id = ClipId(self.clips.len());
        self.clips.push(Clip {
            id,
            radii,
            rect,
            parent_scroll_node_id,
            parent_clip_id,
            mask: None,
            outline: None,
        });
        id
    }

    pub(super) fn add_outline(
        &mut self,
        outline: Outline,
        parent_scroll_node_id: ScrollTreeNodeId,
        parent_clip_id: ClipId,
    ) -> ClipId {
        let rect = outline.as_rect();
        let id = self.add(
            BorderRadius::zero(),
            rect.unwrap_or_else(|| outline.bounds()),
            parent_scroll_node_id,
            parent_clip_id,
        );
        if rect.is_none() && !outline.lines.is_empty() {
            self.clips[id.0].outline = Some(outline);
        }
        id
    }

    /// The id in `clip-path: url(#id)`, as it is written there. Elements in other files are not supported.
    fn id_of_clip_path(url: &ComputedUrl) -> Option<String> {
        let url = url.url()?;
        // `#id` in a stylesheet has the address of that sheet here.
        if url.path().ends_with(".svg") {
            return None;
        }
        url.fragment().filter(|id| !id.is_empty()).map(str::to_owned)
    }

    /// Sanderling: adds the mask of a box, if it has one. What the mask is made of is only looked
    /// at when a display list is built, as it can change without a new `StackingContextTree`.
    pub(super) fn add_for_mask(
        &mut self,
        mask: MaskedBox,
        parent_scroll_node_id: ScrollTreeNodeId,
        parent_clip_id: ClipId,
    ) -> ClipId {
        const FAR: f32 = 1e6;
        let everything = LayoutRect::new(LayoutPoint::new(-FAR, -FAR), LayoutPoint::new(FAR, FAR));
        let id = self.add(
            BorderRadius::zero(),
            everything,
            parent_scroll_node_id,
            parent_clip_id,
        );
        self.clips[id.0].mask = Some(mask);
        id
    }

    pub(super) fn add_for_clip_path(
        &mut self,
        clip_path: &ClipPath,
        parent_scroll_node_id: ScrollTreeNodeId,
        parent_clip_chain_id: ClipId,
        box_fragment: &BoxFragmentWithStyle<'_>,
        containing_block_origin: PhysicalPoint<Au>,
    ) -> Option<ClipId> {
        if let ClipPath::Url(url) = clip_path {
            let id = Self::id_of_clip_path(url)?;
            let clip_path = self.clip_paths.get(&id).cloned();
            self.wanted_clip_paths.insert(id);
            let reference = BuilderForBoxFragment::new(box_fragment, containing_block_origin);
            let zoom = box_fragment.style().effective_zoom.value();
            let outline = Outline::of_clip_path(&clip_path?, reference.border_rect, zoom);
            return Some(self.add_outline(outline, parent_scroll_node_id, parent_clip_chain_id));
        }
        let geometry_box = match clip_path {
            ClipPath::Shape(_, ShapeGeometryBox::ShapeBox(shape_box)) => *shape_box,
            ClipPath::Shape(_, ShapeGeometryBox::ElementDependent) => ShapeBox::BorderBox,
            ClipPath::Box(ShapeGeometryBox::ShapeBox(shape_box)) => *shape_box,
            ClipPath::Box(ShapeGeometryBox::ElementDependent) => ShapeBox::BorderBox,
            _ => return None,
        };
        let fragment_builder = BuilderForBoxFragment::new(box_fragment, containing_block_origin);
        let layout_rect = reference_box(&fragment_builder, geometry_box);
        if let ClipPath::Shape(shape, _) = clip_path {
            match **shape {
                BasicShape::Circle(_) | BasicShape::Ellipse(_) | BasicShape::Rect(_) => {
                    let (radii, rect) = rounded_rect_of_shape(shape, layout_rect)?;
                    Some(self.add(radii, rect, parent_scroll_node_id, parent_clip_chain_id))
                },
                BasicShape::Polygon(_) | BasicShape::PathOrShape(_) => {
                    let zoom = box_fragment.style().effective_zoom.value();
                    let outline = Outline::of_shape(shape, layout_rect, zoom)?;
                    Some(self.add_outline(outline, parent_scroll_node_id, parent_clip_chain_id))
                },
            }
        } else {
            // Sanderling: the corners of the box count, with their `corner-shape`.
            let fragment = fragment_builder.fragment;
            let outwards = match geometry_box {
                ShapeBox::MarginBox => fragment.margin().to_webrender(),
                ShapeBox::BorderBox => LayoutSideOffsets::zero(),
                ShapeBox::PaddingBox => -fragment.border().to_webrender(),
                ShapeBox::ContentBox => -(fragment.border() + fragment.padding()).to_webrender(),
            };
            if let Some(outline) = fragment_builder.shaped_outline(outwards) {
                return Some(self.add_outline(outline, parent_scroll_node_id, parent_clip_chain_id));
            }
            Some(self.add(
                match geometry_box {
                    ShapeBox::MarginBox => compute_margin_box_radius(
                        fragment_builder.border_radius(),
                        layout_rect.size(),
                        fragment_builder.fragment,
                    ),
                    _ => fragment_builder.border_radius(),
                },
                layout_rect,
                parent_scroll_node_id,
                parent_clip_chain_id,
            ))
        }
    }
}

fn reference_box(fragment: &BuilderForBoxFragment, shape_box: ShapeBox) -> LayoutRect {
    match shape_box {
        ShapeBox::BorderBox => fragment.border_rect,
        ShapeBox::ContentBox => *fragment.content_rect(),
        ShapeBox::PaddingBox => *fragment.padding_rect(),
        ShapeBox::MarginBox => *fragment.margin_rect(),
    }
}

/// Sanderling: the shape that text runs along beside a float with `shape-outside`. Its place is
/// relative to the margin box of the float.
pub(crate) fn outline_of_float(fragment: &BoxFragment) -> Option<Outline> {
    let style = fragment.style();
    let shape_outside = &style.get_box().shape_outside;
    let shape_box = match shape_outside {
        // TODO: Support images.
        ShapeOutside::None | ShapeOutside::Image(_) => return None,
        ShapeOutside::Shape(_, shape_box) | ShapeOutside::Box(shape_box) => shape_box,
    };
    let origin = fragment.margin_rect().to_webrender().min.to_vector();
    let reference = match shape_box {
        ShapeBox::BorderBox => fragment.border_rect(),
        ShapeBox::ContentBox => fragment.content_rect(),
        ShapeBox::PaddingBox => fragment.padding_rect(),
        ShapeBox::MarginBox => fragment.margin_rect(),
    };
    let reference = reference.to_webrender().translate(-origin);
    let (radii, rect) = match shape_outside {
        ShapeOutside::Shape(shape, _) => {
            if let Some(outline) =
                Outline::of_shape(shape, reference, style.effective_zoom.value())
            {
                return Some(outline);
            }
            rounded_rect_of_shape(shape, reference)?
        },
        _ => {
            let radii = match shape_box {
                ShapeBox::MarginBox => {
                    compute_margin_box_radius(fragment.border_radius(), reference.size(), fragment)
                },
                _ => {
                    let outer = fragment.border_rect().to_webrender().translate(-origin);
                    inner_radii(fragment.border_radius(), outer, reference)
                },
            };
            (radii, reference)
        },
    };
    Some(Outline::of_rounded_rect(rect, &radii))
}

/// The corners of a box that lies within one with these corners.
fn inner_radii(radii: BorderRadius, outer: LayoutRect, inner: LayoutRect) -> BorderRadius {
    let (before, after) = (inner.min - outer.min, outer.max - inner.max);
    let corner = |radius: LayoutSize, x: f32, y: f32| {
        LayoutSize::new((radius.width - x).max(0.), (radius.height - y).max(0.))
    };
    BorderRadius {
        top_left: corner(radii.top_left, before.x, before.y),
        top_right: corner(radii.top_right, after.x, before.y),
        bottom_right: corner(radii.bottom_right, after.x, after.y),
        bottom_left: corner(radii.bottom_left, before.x, after.y),
    }
}

/// The corners and the rectangle of an `inset()`, `circle()` or `ellipse()`.
pub(crate) fn rounded_rect_of_shape(
    shape: &BasicShape,
    layout_box: LayoutRect,
) -> Option<(BorderRadius, LayoutRect)> {
    match shape {
        BasicShape::Rect(rect) => {
            let box_height = Length::new(layout_box.height());
            let box_width = Length::new(layout_box.width());
            let insets = LayoutSideOffsets::new(
                rect.rect.0.resolve(box_height).px(),
                rect.rect.1.resolve(box_width).px(),
                rect.rect.2.resolve(box_height).px(),
                rect.rect.3.resolve(box_width).px(),
            );

            // `inner_rect()` will cause an assertion failure if the insets are larger than the
            // rectangle dimension.
            let shape_rect = if insets.left + insets.right >= layout_box.width() ||
                insets.top + insets.bottom > layout_box.height()
            {
                LayoutRect::from_origin_and_size(layout_box.min, LayoutSize::zero())
            } else {
                layout_box.to_rect().inner_rect(insets).to_box2d()
            };

            let corner = |corner: &style::values::computed::BorderCornerRadius| {
                LayoutSize::new(
                    corner.0.width.0.resolve(box_width).px(),
                    corner.0.height.0.resolve(box_height).px(),
                )
            };
            let radii = webrender_api::BorderRadius {
                top_left: corner(&rect.round.top_left),
                top_right: corner(&rect.round.top_right),
                bottom_left: corner(&rect.round.bottom_left),
                bottom_right: corner(&rect.round.bottom_right),
            };
            Some((radii, shape_rect))
        },
        BasicShape::Circle(circle) => {
            let center = match &circle.position {
                GenericPositionOrAuto::Position(position) => position.clone(),
                GenericPositionOrAuto::Auto => Position::center(),
            };
            let anchor_x = center.horizontal.resolve(Length::new(layout_box.width()));
            let anchor_y = center.vertical.resolve(Length::new(layout_box.height()));
            let center = layout_box
                .min
                .add_size(&LayoutSize::new(anchor_x.px(), anchor_y.px()));

            let radius = compute_shape_radius_for_circle(
                center,
                &circle.radius,
                layout_box.min,
                layout_box.max,
            );
            let radius = LayoutSize::new(radius, radius);
            let radii = webrender_api::BorderRadius {
                top_left: radius,
                top_right: radius,
                bottom_left: radius,
                bottom_right: radius,
            };
            let start = center.add_size(&-radius);
            let rect = LayoutRect::from_origin_and_size(start, radius * 2.);
            Some((radii, rect))
        },
        BasicShape::Ellipse(ellipse) => {
            let center = match &ellipse.position {
                GenericPositionOrAuto::Position(position) => position.clone(),
                GenericPositionOrAuto::Auto => Position::center(),
            };
            let anchor_x = center.horizontal.resolve(Length::new(layout_box.width()));
            let anchor_y = center.vertical.resolve(Length::new(layout_box.height()));
            let center = layout_box
                .min
                .add_size(&LayoutSize::new(anchor_x.px(), anchor_y.px()));

            let radius = compute_shape_radius_for_ellipse(
                center,
                (&ellipse.semiaxis_x, &ellipse.semiaxis_y),
                layout_box.min,
                layout_box.max,
            );

            let radii = webrender_api::BorderRadius {
                top_left: radius,
                top_right: radius,
                bottom_left: radius,
                bottom_right: radius,
            };
            let start = center.add_size(&-radius);
            let rect = LayoutRect::from_origin_and_size(start, radius * 2.);
            Some((radii, rect))
        },
        _ => None,
    }
}

fn compute_shape_radius_for_circle(
    center: LayoutPoint,
    radius: &GenericShapeRadius<LengthPercentage>,
    min_edge: LayoutPoint,
    max_edge: LayoutPoint,
) -> f32 {
    let distance_from_min_edge = (min_edge - center).abs();
    let distance_from_max_edge = (max_edge - center).abs();
    match radius {
        GenericShapeRadius::FarthestSide => {
            let x = distance_from_min_edge.x.max(distance_from_max_edge.x);
            let y = distance_from_min_edge.y.max(distance_from_max_edge.y);
            x.max(y)
        },
        GenericShapeRadius::ClosestSide => {
            let x = distance_from_min_edge.x.min(distance_from_max_edge.x);
            let y = distance_from_min_edge.y.min(distance_from_max_edge.y);
            x.min(y)
        },
        GenericShapeRadius::FarthestCorner => {
            let x = distance_from_min_edge.x.max(distance_from_max_edge.x);
            let y = distance_from_min_edge.y.max(distance_from_max_edge.y);
            x.hypot(y)
        },
        GenericShapeRadius::ClosestCorner => {
            let x = distance_from_min_edge.x.min(distance_from_max_edge.x);
            let y = distance_from_min_edge.y.min(distance_from_max_edge.y);
            x.hypot(y)
        },
        GenericShapeRadius::Length(length) => {
            // https://www.w3.org/TR/css-shapes/#direction-agnostic-size
            let size = max_edge - min_edge;
            let basis = size.x.hypot(size.y) / std::f32::consts::SQRT_2;
            length.0.resolve(Length::new(basis)).px()
        },
    }
}

fn compute_shape_radius_for_ellipse(
    center: LayoutPoint,
    radius: (
        &GenericShapeRadius<LengthPercentage>,
        &GenericShapeRadius<LengthPercentage>,
    ),
    min_edge: LayoutPoint,
    max_edge: LayoutPoint,
) -> LayoutSize {
    let distance_from_min_edge = (min_edge - center).abs();
    let distance_from_max_edge = (max_edge - center).abs();

    // FIXME: The logic for FarthestCorner and ClosestCorner matches other browsers,
    // but it incorrectly assumes that the ellipse's aspect ratio should be 1:1.
    // It's also not clear what to do when only one axis is set to a corner value,
    // see <https://github.com/w3c/csswg-drafts/issues/14010>.
    let farthest_corner = LazyCell::new(|| {
        let x = distance_from_min_edge.x.max(distance_from_max_edge.x);
        let y = distance_from_min_edge.y.max(distance_from_max_edge.y);
        x.hypot(y)
    });
    let closest_corner = LazyCell::new(|| {
        let x = distance_from_min_edge.x.min(distance_from_max_edge.x);
        let y = distance_from_min_edge.y.min(distance_from_max_edge.y);
        x.hypot(y)
    });

    let radius_x = match radius.0 {
        GenericShapeRadius::FarthestSide => distance_from_min_edge.x.max(distance_from_max_edge.x),
        GenericShapeRadius::ClosestSide => distance_from_min_edge.x.min(distance_from_max_edge.x),
        GenericShapeRadius::FarthestCorner => *farthest_corner,
        GenericShapeRadius::ClosestCorner => *closest_corner,
        GenericShapeRadius::Length(length) => {
            length.0.resolve(Length::new(max_edge.x - min_edge.x)).px()
        },
    };
    let radius_y = match radius.1 {
        GenericShapeRadius::FarthestSide => distance_from_min_edge.y.max(distance_from_max_edge.y),
        GenericShapeRadius::ClosestSide => distance_from_min_edge.y.min(distance_from_max_edge.y),
        GenericShapeRadius::FarthestCorner => *farthest_corner,
        GenericShapeRadius::ClosestCorner => *closest_corner,
        GenericShapeRadius::Length(length) => {
            length.0.resolve(Length::new(max_edge.y - min_edge.y)).px()
        },
    };
    LayoutSize::new(radius_x, radius_y)
}
