/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: boxes that are moved along a path, with `offset-path` and the properties around it.
//! <https://drafts.fxtf.org/motion-1/>

use app_units::Au;
use euclid::{Angle, Rect};
use kurbo::{
    BezPath, ParamCurve, ParamCurveArclen, ParamCurveDeriv, PathEl, PathSeg, Point, Shape, Vec2,
};
use style::properties::ComputedValues;
use style::values::computed::basic_shape::{BasicShape, PathOrShapeFunction};
use style::values::computed::motion::{OffsetPath, OffsetPathFunction, OffsetPosition, RayFunction};
use style::values::computed::{CSSPixelLength, LengthPercentage, Position};
use style::values::generics::motion::RaySize;
use style::values::generics::position::GenericPositionOrAuto;
use style::values::specified::motion::CoordBox;
use style_traits::CSSPixel;
use webrender_api::BorderRadius;
use webrender_api::units::{LayoutPoint, LayoutRect, LayoutTransform, LayoutVector2D};

use crate::display_list::rounded_rect_of_shape;
use crate::shapes::{path_of_shape, rounded_rect_path};

/// How exact lengths are, in CSS pixels.
const ACCURACY: f64 = 0.01;

/// The edges of the box that establishes the containing block, which paths are drawn along.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct PathBoxes {
    pub(crate) border: LayoutRect,
    pub(crate) padding: LayoutRect,
    pub(crate) content: LayoutRect,
    pub(crate) radii: BorderRadius,
}

/// Where a box is put: a place in the coordinates of `border_rect`, and the direction there, clockwise
/// in radians from the x axis.
struct Place {
    point: LayoutPoint,
    direction: f64,
}

/// The transform for a box, from the point that its other transforms turn around. `boxes` is not
/// known everywhere, and then there is only one for paths that begin at the box itself.
pub(crate) fn transform(
    style: &ComputedValues,
    border_rect: &Rect<Au, CSSPixel>,
    origin: LayoutPoint,
    boxes: Option<&PathBoxes>,
) -> Option<LayoutTransform> {
    let properties = style.get_box();
    let (function, coord_box) = match &properties.offset_path {
        OffsetPath::None => return None,
        OffsetPath::CoordBox(coord_box) => (None, *coord_box),
        OffsetPath::OffsetPath { path, coord_box } => (Some(&**path), *coord_box),
    };
    let corner = LayoutPoint::new(
        border_rect.origin.x.to_f32_px(),
        border_rect.origin.y.to_f32_px(),
    );
    let size = LayoutVector2D::new(
        border_rect.size.width.to_f32_px(),
        border_rect.size.height.to_f32_px(),
    );
    let reference = boxes.map(|boxes| match coord_box {
        CoordBox::ContentBox | CoordBox::FillBox => boxes.content,
        CoordBox::PaddingBox => boxes.padding,
        CoordBox::BorderBox | CoordBox::StrokeBox | CoordBox::ViewBox => boxes.border,
    });
    let distance = &properties.offset_distance;
    let place = match function {
        Some(OffsetPathFunction::Url(_)) => return None,
        Some(OffsetPathFunction::Ray(ray)) => {
            let reference = reference?;
            let start = start_of_ray(ray, &properties.offset_position, reference, corner);
            place_on_ray(ray, start, reference, distance, size.x.max(size.y))
        },
        Some(OffsetPathFunction::Shape(shape @ BasicShape::PathOrShape(_)))
            if path_is_without_units(shape) =>
        {
            // Unlike the others, this one begins at the box.
            let around = LayoutRect::new(corner, corner + size);
            let (path, _) = path_of_shape(shape, around, style.effective_zoom.value())?;
            place_on_path(&path, corner, distance)?
        },
        Some(OffsetPathFunction::Shape(shape)) => {
            let reference = reference?;
            let shape = with_position(shape, &properties.offset_position, reference, corner);
            let zoom = style.effective_zoom.value();
            match path_of_shape(&shape, reference, zoom) {
                Some((path, _)) => place_on_path(&path, reference.min, distance)?,
                None => {
                    let (radii, rect) = rounded_rect_of_shape(&shape, reference)?;
                    let path = if matches!(shape, BasicShape::Rect(_)) {
                        closed(rounded_rect_path(rect, &radii, true))
                    } else {
                        let radii = Vec2::new(rect.width() as f64 / 2., rect.height() as f64 / 2.);
                        let center = rect.center();
                        kurbo::Ellipse::new((center.x as f64, center.y as f64), radii, 0.)
                            .to_path(ACCURACY)
                    };
                    place_on_path(&path, LayoutPoint::zero(), distance)?
                },
            }
        },
        None => {
            let radii = match coord_box {
                CoordBox::BorderBox | CoordBox::StrokeBox | CoordBox::ViewBox => boxes?.radii,
                _ => BorderRadius::zero(),
            };
            let path = closed(rounded_rect_path(reference?, &radii, true));
            place_on_path(&path, LayoutPoint::zero(), distance)?
        },
    };

    let anchor = match &properties.offset_anchor {
        GenericPositionOrAuto::Auto => origin,
        GenericPositionOrAuto::Position(position) => within(position, size),
    };
    let turn = &properties.offset_rotate;
    let mut angle = turn.angle.radians() as f64;
    if turn.auto {
        angle += place.direction;
    }
    let shift = anchor - origin;
    let way = place.point - (corner + anchor.to_vector());
    Some(
        LayoutTransform::translation(-shift.x, -shift.y, 0.)
            .then_rotate(0., 0., 1., Angle::radians(angle as f32))
            .then_translate((shift + way).to_3d()),
    )
}

/// `path()` has no units, `shape()` has.
fn path_is_without_units(shape: &BasicShape) -> bool {
    matches!(
        shape,
        BasicShape::PathOrShape(PathOrShapeFunction::Path(_))
    )
}

fn within(position: &Position, size: LayoutVector2D) -> LayoutPoint {
    LayoutPoint::new(
        position.horizontal.resolve(CSSPixelLength::new(size.x)).px(),
        position.vertical.resolve(CSSPixelLength::new(size.y)).px(),
    )
}

/// `offset-position`, for paths that do not say where they begin.
fn start(position: &OffsetPosition, reference: LayoutRect, corner: LayoutPoint) -> LayoutPoint {
    match position {
        OffsetPosition::Normal => reference.center(),
        OffsetPosition::Auto => corner,
        OffsetPosition::Position(position) => {
            reference.min + within(position, reference.max - reference.min).to_vector()
        },
    }
}

fn start_of_ray(
    ray: &RayFunction,
    position: &OffsetPosition,
    reference: LayoutRect,
    corner: LayoutPoint,
) -> LayoutPoint {
    match &ray.position {
        GenericPositionOrAuto::Auto => start(position, reference, corner),
        GenericPositionOrAuto::Position(position) => {
            reference.min + within(position, reference.max - reference.min).to_vector()
        },
    }
}

/// A circle or an ellipse with its center, which it need not have in the style.
fn with_position(
    shape: &BasicShape,
    position: &OffsetPosition,
    reference: LayoutRect,
    corner: LayoutPoint,
) -> BasicShape {
    let mut shape = shape.clone();
    let place = match &mut shape {
        BasicShape::Circle(circle) => &mut circle.position,
        BasicShape::Ellipse(ellipse) => &mut ellipse.position,
        _ => return shape,
    };
    if matches!(place, GenericPositionOrAuto::Auto) {
        let start = start(position, reference, corner) - reference.min;
        let length = |value| LengthPercentage::new_length(CSSPixelLength::new(value));
        *place = GenericPositionOrAuto::Position(Position::new(length(start.x), length(start.y)));
    }
    shape
}

/// <https://drafts.fxtf.org/motion-1/#ray-function>
fn place_on_ray(
    ray: &RayFunction,
    start: LayoutPoint,
    reference: LayoutRect,
    distance: &LengthPercentage,
    size: f32,
) -> Place {
    // Zero is upwards.
    let direction = ray.angle.radians() as f64 - std::f64::consts::FRAC_PI_2;
    let to_min = start - reference.min;
    let to_max = reference.max - start;
    let nearest = |one: f32, other: f32| one.abs().min(other.abs());
    let farthest = |one: f32, other: f32| one.abs().max(other.abs());
    let mut length = match ray.size {
        RaySize::ClosestSide => nearest(to_min.x, to_max.x).min(nearest(to_min.y, to_max.y)),
        RaySize::FarthestSide => farthest(to_min.x, to_max.x).max(farthest(to_min.y, to_max.y)),
        RaySize::ClosestCorner => nearest(to_min.x, to_max.x).hypot(nearest(to_min.y, to_max.y)),
        RaySize::FarthestCorner => {
            farthest(to_min.x, to_max.x).hypot(farthest(to_min.y, to_max.y))
        },
        RaySize::Sides => {
            let is_outside =
                to_min.x < 0. || to_min.y < 0. || to_max.x < 0. || to_max.y < 0.;
            let (across, down) = (direction.cos() as f32, direction.sin() as f32);
            let until = |along: f32, before: f32, after: f32| {
                if along.abs() < 1e-6 {
                    f32::INFINITY
                } else if along > 0. {
                    after / along
                } else {
                    before / -along
                }
            };
            if is_outside {
                0.
            } else {
                until(across, to_min.x, to_max.x).min(until(down, to_min.y, to_max.y))
            }
        },
    };
    if ray.contain {
        length = (length - size / 2.).max(0.);
    }
    let distance = distance.resolve(CSSPixelLength::new(length)).px();
    Place {
        point: start +
            LayoutVector2D::new(direction.cos() as f32, direction.sin() as f32) * distance,
        direction,
    }
}

fn closed(mut path: BezPath) -> BezPath {
    path.close_path();
    path
}

fn place_on_path(path: &BezPath, origin: LayoutPoint, distance: &LengthPercentage) -> Option<Place> {
    let segments: Vec<(PathSeg, f64)> = path
        .segments()
        .map(|segment| (segment, segment.arclen(ACCURACY)))
        .filter(|(_, length)| *length > 0. && length.is_finite())
        .collect();
    let at = |point: Point, direction: f64| Place {
        point: origin + LayoutVector2D::new(point.x as f32, point.y as f32),
        direction,
    };
    let Some(((last, _), first)) = segments.last().zip(segments.first()) else {
        // Nowhere to go.
        let PathEl::MoveTo(start) = *path.elements().first()? else {
            return None;
        };
        return Some(at(start, 0.));
    };
    let total: f64 = segments.iter().map(|(_, length)| length).sum();
    let mut left = distance.resolve(CSSPixelLength::new(total as f32)).px() as f64;
    let is_closed = matches!(path.elements().last(), Some(PathEl::ClosePath)) ||
        first.0.eval(0.).distance(last.eval(1.)) < ACCURACY;
    left = if is_closed {
        left.rem_euclid(total)
    } else {
        left.clamp(0., total)
    };
    for (segment, length) in &segments {
        if left <= *length {
            let share = segment.inv_arclen(left, ACCURACY);
            return Some(at(segment.eval(share), direction(segment, share)));
        }
        left -= length;
    }
    Some(at(last.eval(1.), direction(last, 1.)))
}

fn direction(segment: &PathSeg, share: f64) -> f64 {
    let along = match segment {
        PathSeg::Line(line) => line.p1 - line.p0,
        PathSeg::Quad(curve) => curve.deriv().eval(share).to_vec2(),
        PathSeg::Cubic(curve) => curve.deriv().eval(share).to_vec2(),
    };
    if along.hypot() > 1e-9 {
        return along.atan2();
    }
    // At the end of a curve whose control point is there too.
    let (before, after) = ((share - 0.01).max(0.), (share + 0.01).min(1.));
    (segment.eval(after) - segment.eval(before)).atan2()
}
