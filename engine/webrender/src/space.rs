/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */


//! Utilities to deal with coordinate spaces.

use std::fmt;

use euclid::{Transform3D, Box2D, Point2D, Size2D, Vector2D};

use api::units::*;
use crate::spatial_tree::{SpatialTree, CoordinateSpaceMapping, SpatialNodeIndex, VisibleFace, SpatialNodeContainer};
use crate::util::project_rect;
use crate::util::{MatrixHelpers, RectHelpers, ScaleOffset};

/// Sanderling: inline SSE2 rounding (round half away from zero) matching IEEE-754 `f32::round()`
/// bit-for-bit across all 2^32 f32 values while avoiding external MSVCRT `roundf` -> `_fd_int`.
/// Every finite IEEE-754 f32 with `|x| >= 2^23` (8_388_608.0) is already an exact integer.
#[inline(always)]
pub(crate) fn fast_round_f32(x: f32) -> f32 {
    let t = x.abs();
    if t < 8_388_608.0 {
        let i = t as i32;
        let f = t - (i as f32);
        let r = (i + (f >= 0.5) as i32) as f32;
        r.copysign(x)
    } else {
        x
    }
}

/// Sanderling: inline SSE2 floor matching IEEE-754 `f32::floor()` bit-for-bit across all 2^32 f32
/// values (including `-0.0`, subnormals, `>= 2^23`, `NaN`, and `Inf`) without calling MSVCRT `floorf`.
#[allow(dead_code)]
#[inline(always)]
pub(crate) fn fast_floor_f32(x: f32) -> f32 {
    if x.abs() < 8_388_608.0 {
        let i = x as i32;
        let f = i as f32;
        let r = (i - (f > x) as i32) as f32;
        if r == 0.0 { r.copysign(x) } else { r }
    } else {
        x
    }
}

/// Sanderling: inline SSE2 ceil matching IEEE-754 `f32::ceil()` bit-for-bit across all 2^32 f32
/// values (including `-0.0`, `(-1.0, 0.0)` -> `-0.0`, `>= 2^23`, `NaN`, and `Inf`) without calling
/// MSVCRT `ceilf`.
#[inline(always)]
pub(crate) fn fast_ceil_f32(x: f32) -> f32 {
    if x.abs() < 8_388_608.0 {
        let i = x as i32;
        let f = i as f32;
        let r = (i + (f < x) as i32) as f32;
        if r == 0.0 { r.copysign(x) } else { r }
    } else {
        x
    }
}

#[inline(always)]
pub(crate) fn fast_round_point<U>(p: Point2D<f32, U>) -> Point2D<f32, U> {
    Point2D::new(fast_round_f32(p.x), fast_round_f32(p.y))
}

#[inline(always)]
pub(crate) fn fast_ceil_size<U>(s: Size2D<f32, U>) -> Size2D<f32, U> {
    Size2D::new(fast_ceil_f32(s.width), fast_ceil_f32(s.height))
}


#[derive(Debug, Clone)]
pub struct SpaceMapper<F, T> {
    kind: CoordinateSpaceMapping<F, T>,
    pub ref_spatial_node_index: SpatialNodeIndex,
    pub current_target_spatial_node_index: SpatialNodeIndex,
    pub bounds: Box2D<f32, T>,
    visible_face: VisibleFace,
}

impl<F, T> SpaceMapper<F, T> where F: fmt::Debug {
    pub fn new(
        ref_spatial_node_index: SpatialNodeIndex,
        bounds: Box2D<f32, T>,
    ) -> Self {
        SpaceMapper {
            kind: CoordinateSpaceMapping::Local,
            ref_spatial_node_index,
            current_target_spatial_node_index: ref_spatial_node_index,
            bounds,
            visible_face: VisibleFace::Front,
        }
    }

    pub fn new_with_target(
        ref_spatial_node_index: SpatialNodeIndex,
        target_node_index: SpatialNodeIndex,
        bounds: Box2D<f32, T>,
        spatial_tree: &SpatialTree,
    ) -> Self {
        let mut mapper = Self::new(ref_spatial_node_index, bounds);
        mapper.set_target_spatial_node(target_node_index, spatial_tree);
        mapper
    }

    pub fn set_target_spatial_node(
        &mut self,
        target_node_index: SpatialNodeIndex,
        spatial_tree: &SpatialTree,
    ) {
        if target_node_index == self.current_target_spatial_node_index {
            return
        }

        let ref_spatial_node = spatial_tree.get_spatial_node(self.ref_spatial_node_index);
        let target_spatial_node = spatial_tree.get_spatial_node(target_node_index);
        self.visible_face = VisibleFace::Front;

        self.kind = if self.ref_spatial_node_index == target_node_index {
            CoordinateSpaceMapping::Local
        } else if ref_spatial_node.coordinate_system_id == target_spatial_node.coordinate_system_id {
            let scale_offset = target_spatial_node.content_transform
                .then(&ref_spatial_node.content_transform.inverse());
            CoordinateSpaceMapping::ScaleOffset(scale_offset)
        } else {
            let transform = spatial_tree
                .get_relative_transform_with_face(
                    target_node_index,
                    self.ref_spatial_node_index,
                    Some(&mut self.visible_face),
                )
                .into_transform()
                .with_source::<F>()
                .with_destination::<T>();
            CoordinateSpaceMapping::Transform(transform)
        };

        self.current_target_spatial_node_index = target_node_index;
    }

    pub fn get_transform(&self) -> Transform3D<f32, F, T> {
        match self.kind {
            CoordinateSpaceMapping::Local => {
                Transform3D::identity()
            }
            CoordinateSpaceMapping::ScaleOffset(ref scale_offset) => {
                scale_offset.to_transform()
            }
            CoordinateSpaceMapping::Transform(transform) => {
                transform
            }
        }
    }

    pub fn unmap(&self, rect: &Box2D<f32, T>) -> Option<Box2D<f32, F>> {
        match self.kind {
            CoordinateSpaceMapping::Local => {
                Some(rect.cast_unit())
            }
            CoordinateSpaceMapping::ScaleOffset(ref scale_offset) => {
                Some(scale_offset.unmap_rect(rect))
            }
            CoordinateSpaceMapping::Transform(ref transform) => {
                transform.inverse_rect_footprint(rect)
            }
        }
    }

    pub fn map(&self, rect: &Box2D<f32, F>) -> Option<Box2D<f32, T>> {
        match self.kind {
            CoordinateSpaceMapping::Local => {
                Some(rect.cast_unit())
            }
            CoordinateSpaceMapping::ScaleOffset(ref scale_offset) => {
                Some(scale_offset.map_rect(rect))
            }
            CoordinateSpaceMapping::Transform(ref transform) => {
                match project_rect(transform, rect, &self.bounds) {
                    Some(bounds) => {
                        Some(bounds)
                    }
                    None => {
                        warn!("parent relative transform can't transform the primitive rect for {:?}", rect);
                        None
                    }
                }
            }
        }
    }

    // Attempt to return a rect that is contained in the mapped rect.
    pub fn map_inner_bounds(&self, rect: &Box2D<f32, F>) -> Option<Box2D<f32, T>> {
        match self.kind {
            CoordinateSpaceMapping::Local => {
                Some(rect.cast_unit())
            }
            CoordinateSpaceMapping::ScaleOffset(ref scale_offset) => {
                Some(scale_offset.map_rect(rect))
            }
            CoordinateSpaceMapping::Transform(..) => {
                // We could figure out a rect that is contained in the transformed rect but
                // for now we do the simple thing here and bail out.
                return None;
            }
        }
    }

    // Map a local space point to the target coordinate space
    pub fn map_point(&self, p: Point2D<f32, F>) -> Option<Point2D<f32, T>> {
        match self.kind {
            CoordinateSpaceMapping::Local => {
                Some(p.cast_unit())
            }
            CoordinateSpaceMapping::ScaleOffset(ref scale_offset) => {
                Some(scale_offset.map_point(&p))
            }
            CoordinateSpaceMapping::Transform(ref transform) => {
                transform.transform_point2d(p)
            }
        }
    }

    pub fn map_vector(&self, v: Vector2D<f32, F>) -> Vector2D<f32, T> {
        match self.kind {
            CoordinateSpaceMapping::Local => {
                v.cast_unit()
            }
            CoordinateSpaceMapping::ScaleOffset(ref scale_offset) => {
                scale_offset.map_vector(&v)
            }
            CoordinateSpaceMapping::Transform(ref transform) => {
                transform.transform_vector2d(v)
            }
        }
    }

    pub fn as_2d_scale_offset(&self) -> Option<ScaleOffset> {
        self.kind.as_2d_scale_offset()
    }
}


#[derive(Clone, Copy, Debug)]
enum SnappingTransform {
    None,
    /// Sanderling: identity transform (`scale == (1, 1)`, `offset == (0, 0)`) — round directly
    /// without multiply/add/subtract/divide.
    Identity,
    /// Sanderling: pure 2D translation (`scale == (1, 1)`) — avoids 4 multiplies and 4 divisions
    /// per snapped rect.
    Offset(euclid::default::Vector2D<f32>),
    ScaleOffset(ScaleOffset),
}

#[derive(Clone, Debug)]
pub struct SpaceSnapper {
    ref_spatial_node_index: SpatialNodeIndex,
    current_target_spatial_node_index: SpatialNodeIndex,
    snapping_transform: SnappingTransform,
    raster_pixel_scale: RasterPixelScale,
}

impl SpaceSnapper {
    pub fn new(
        ref_spatial_node_index: SpatialNodeIndex,
        raster_pixel_scale: RasterPixelScale,
    ) -> Self {
        SpaceSnapper {
            ref_spatial_node_index,
            current_target_spatial_node_index: SpatialNodeIndex::INVALID,
            snapping_transform: SnappingTransform::None,
            raster_pixel_scale,
        }
    }

    #[inline]
    pub fn set_target_spatial_node<S: SpatialNodeContainer>(
        &mut self,
        target_node_index: SpatialNodeIndex,
        spatial_tree: &S,
    ) {
        if target_node_index == self.current_target_spatial_node_index {
            return
        }

        let ref_snap = spatial_tree.get_node_info(self.ref_spatial_node_index).snapping_transform;
        let target_snap = spatial_tree.get_node_info(target_node_index).snapping_transform;

        self.current_target_spatial_node_index = target_node_index;
        self.snapping_transform = match (ref_snap, target_snap) {
            (Some(ref ref_scale_offset), Some(ref target_scale_offset)) => {
                // Sanderling: fast-path identity reference frame at raster scale 1.0 (the common
                // root-reference-frame case) to skip `pre_scale`, `inverse`, and `then`.
                let scale_offset = if self.raster_pixel_scale.0 == 1.0 && ref_scale_offset.is_identity() {
                    *target_scale_offset
                } else {
                    target_scale_offset
                        .pre_scale(self.raster_pixel_scale.0)
                        .then(&ref_scale_offset.inverse())
                };
                if scale_offset.is_identity() {
                    SnappingTransform::Identity
                } else if scale_offset.scale.x == 1.0 && scale_offset.scale.y == 1.0 {
                    SnappingTransform::Offset(scale_offset.offset)
                } else {
                    SnappingTransform::ScaleOffset(scale_offset)
                }
            }
            _ => SnappingTransform::None,
        };
    }

    #[inline]
    pub fn snap_rect<F>(&self, rect: &Box2D<f32, F>) -> Box2D<f32, F> where F: fmt::Debug {
        debug_assert!(self.current_target_spatial_node_index != SpatialNodeIndex::INVALID);
        // RectHelpers::snap follows Euclid's (edge + 0.5).floor(). Point snapping
        // uses f32::round(), which sends negative half pixels in the other direction.
        match self.snapping_transform {
            SnappingTransform::Identity => {
                // Sanderling: preserve ScaleOffset::map_rect's invalid-rect clamping (`min > max`).
                let x0 = rect.min.x;
                let y0 = rect.min.y;
                let x1 = x0.max(rect.max.x);
                let y1 = y0.max(rect.max.y);
                Box2D::new(rect.min, Point2D::new(x1, y1)).snap()
            }
            SnappingTransform::Offset(offset) => {
                let x0 = rect.min.x + offset.x;
                let y0 = rect.min.y + offset.y;
                let x1 = rect.min.x.max(rect.max.x) + offset.x;
                let y1 = rect.min.y.max(rect.max.y) + offset.y;
                Box2D::<f32, F>::new(Point2D::new(x0, y0), Point2D::new(x1, y1))
                    .snap()
                    .translate(Vector2D::new(-offset.x, -offset.y))
            }
            SnappingTransform::ScaleOffset(ref scale_offset) => {
                let snapped_device_rect: DeviceRect = scale_offset.map_rect(rect).snap();
                scale_offset.unmap_rect(&snapped_device_rect)
            }
            SnappingTransform::None => *rect,
        }
    }

    #[inline]
    pub fn snap_point<F>(&self, point: &Point2D<f32, F>) -> Point2D<f32, F> where F: fmt::Debug {
        debug_assert!(self.current_target_spatial_node_index != SpatialNodeIndex::INVALID);
        match self.snapping_transform {
            SnappingTransform::Identity => fast_round_point(*point),
            SnappingTransform::Offset(offset) => {
                Point2D::new(
                    fast_round_f32(point.x + offset.x) - offset.x,
                    fast_round_f32(point.y + offset.y) - offset.y,
                )
            }
            SnappingTransform::ScaleOffset(ref scale_offset) => {
                let snapped_device_vector: DevicePoint = fast_round_point(scale_offset.map_point(point));
                scale_offset.unmap_point(&snapped_device_vector)
            }
            SnappingTransform::None => *point,
        }
    }
}

#[cfg(test)]
mod snap_tests {
    use super::*;

    fn check(transform: SnappingTransform, mapping: ScaleOffset) {
        let snapper = SpaceSnapper {
            current_target_spatial_node_index: SpatialNodeIndex(1),
            snapping_transform: transform,
            ..SpaceSnapper::new(SpatialNodeIndex(0), RasterPixelScale::new(1.0))
        };
        let below = f32::from_bits(0.5f32.to_bits() - 1);
        let above = f32::from_bits(0.5f32.to_bits() + 1);
        for (x0, y0, x1, y1) in [
            (-3.5, -2.5, -1.5, -0.5),
            (-1.5, -0.5, 0.5, 1.5),
            (-above, -below, below, above),
            (-1.25, -0.25, 0.25, 1.25),
            (-8_388_609.0, -8_388_607.5, 8_388_609.0, 16_777_216.0),
            (1.5, -0.5, -1.5, -1.5), // map_rect clamps inverted bounds.
        ] {
            let rect = LayoutRect::new(LayoutPoint::new(x0, y0), LayoutPoint::new(x1, y1));
            // Preview 25 used Box2D::round in device space. Call Euclid directly
            // so this oracle doesn't share the optimized RectHelpers implementation.
            let mapped: DeviceRect = mapping.map_rect(&rect);
            let expected: LayoutRect = mapping.unmap_rect(&mapped.round());
            assert_eq!(snapper.snap_rect(&rect), expected, "{:?} {:?}", transform, rect);

            let p: DevicePoint = mapping.map_point(&rect.min);
            let rounded = DevicePoint::new(p.x.round(), p.y.round());
            let point: LayoutPoint = mapping.unmap_point(&rounded);
            assert_eq!(snapper.snap_point(&rect.min), point, "{:?} {:?}", transform, rect);
        }
    }

    #[test]
    fn identity() {
        check(SnappingTransform::Identity, ScaleOffset::identity());
    }

    #[test]
    fn translation() {
        let mapping = ScaleOffset::new(1.0, 1.0, 1.0, -1.0);
        check(SnappingTransform::Offset(mapping.offset), mapping);
    }

    #[test]
    fn scaled_and_reflected() {
        let mapping = ScaleOffset::new(2.0, -2.0, 0.0, 0.0);
        check(SnappingTransform::ScaleOffset(mapping), mapping);
    }
}
