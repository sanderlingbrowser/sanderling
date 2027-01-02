/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: the outlines that `polygon()`, `path()` and `shape()` describe, made of straight
//! lines. `clip-path` cuts boxes to them, and lines of text run along them with `shape-outside`.

use std::f64::consts::{PI, SQRT_2};

use kurbo::{Affine, Arc, BezPath, PathEl, Point, SvgArc, Vec2};
use layout_api::DrawnClipPath;
use malloc_size_of_derive::MallocSizeOf;
use style::values::computed::basic_shape::{BasicShape, PathOrShapeFunction};
use style::values::computed::{CSSPixelLength, LengthPercentage};
use style::values::generics::basic_shape::{
    ArcSize, ArcSweep, AxisEndPoint, CommandEndPoint, ControlPoint, ControlReference,
    CoordinatePair, FillRule, GenericShapeCommand,
};
use webrender_api::BorderRadius;
use webrender_api::units::{
    LayoutPoint, LayoutRect, LayoutSideOffsets, LayoutSize, LayoutVector2D,
};

/// How far the straight lines may be from a curve, in CSS pixels.
const TOLERANCE: f64 = 0.05;

#[derive(Clone, Debug, MallocSizeOf, PartialEq)]
pub(crate) struct Outline {
    /// Closed lines: the last point of each is joined to its first one.
    pub(crate) lines: Vec<Vec<LayoutPoint>>,
    pub(crate) is_even_odd: bool,
}

/// The path of a `polygon()`, `path()` or `shape()`, from the upper left corner of the reference box.
pub(crate) fn path_of_shape(
    shape: &BasicShape,
    reference: LayoutRect,
    zoom: f32,
) -> Option<(BezPath, FillRule)> {
    let width = CSSPixelLength::new(reference.width());
    let height = CSSPixelLength::new(reference.height());
    let diagonal = (reference.width() as f64).hypot(reference.height() as f64) / SQRT_2;
    let along_x = |length: &LengthPercentage| length.resolve(width).px() as f64;
    let along_y = |length: &LengthPercentage| length.resolve(height).px() as f64;
    let (path, fill) = match shape {
        BasicShape::Polygon(polygon) => {
            let points: Vec<Point> = polygon
                .coordinates
                .iter()
                .map(|point| Point::new(along_x(&point.0), along_y(&point.1)))
                .collect();
            let path = polygon_path(&points, along_x(&polygon.round).max(0.))?;
            (path, polygon.fill)
        },
        BasicShape::PathOrShape(PathOrShapeFunction::Path(path)) => {
            let zoom = zoom as f64;
            let number = |number: &f32| *number as f64 * zoom;
            let mut pen = Pen::default();
            for command in path.commands() {
                pen.draw(
                    command,
                    &Units {
                        along_x: &number,
                        along_y: &number,
                        place_x: &number,
                        place_y: &number,
                        place: &|place| {
                            Point::new(number(&place.horizontal), number(&place.vertical))
                        },
                        radius: &number,
                        degrees: &|angle| *angle as f64,
                    },
                );
            }
            (pen.path, path.fill)
        },
        BasicShape::PathOrShape(PathOrShapeFunction::Shape(shape)) => {
            let mut pen = Pen::default();
            for command in shape.commands() {
                pen.draw(
                    command,
                    &Units {
                        along_x: &along_x,
                        along_y: &along_y,
                        place_x: &along_x,
                        place_y: &along_y,
                        place: &|place| {
                            Point::new(along_x(&place.horizontal), along_y(&place.vertical))
                        },
                        radius: &|length| {
                            length.resolve(CSSPixelLength::new(diagonal as f32)).px() as f64
                        },
                        degrees: &|angle| angle.degrees() as f64,
                    },
                );
            }
            (pen.path, shape.fill)
        },
        BasicShape::Rect(_) | BasicShape::Circle(_) | BasicShape::Ellipse(_) => return None,
    };
    Some((path, fill))
}

/// A `polygon()`, with corners of this radius. A corner takes no more than half of its two sides.
/// <https://drafts.csswg.org/css-shapes-1/#funcdef-basic-shape-polygon>
fn polygon_path(points: &[Point], radius: f64) -> Option<BezPath> {
    let mut path = BezPath::new();
    let first = *points.first()?;
    if radius <= 0. || points.len() < 3 {
        path.move_to(first);
        points[1..].iter().for_each(|point| path.line_to(*point));
        return Some(path);
    }
    for (index, corner) in points.iter().enumerate() {
        let back = points[(index + points.len() - 1) % points.len()] - *corner;
        let ahead = points[(index + 1) % points.len()] - *corner;
        let (back_length, ahead_length) = (back.hypot(), ahead.hypot());
        let mut add = |point| {
            if path.elements().is_empty() {
                path.move_to(point);
            } else {
                path.line_to(point);
            }
        };
        if back_length <= 0. || ahead_length <= 0. {
            add(*corner);
            continue;
        }
        let (back, ahead) = (back / back_length, ahead / ahead_length);
        let angle = back.dot(ahead).clamp(-1., 1.).acos();
        let slope = (angle / 2.).tan();
        // Nothing to round where the line goes straight on or comes back the same way.
        if slope <= 1e-6 || slope >= 1e6 {
            add(*corner);
            continue;
        }
        let distance = (radius / slope).min(back_length / 2.).min(ahead_length / 2.);
        let handle = 4. / 3. * ((PI - angle) / 4.).tan() * distance * slope;
        let (start, end) = (*corner + back * distance, *corner + ahead * distance);
        add(start);
        path.curve_to(start - back * handle, end - ahead * handle, end);
    }
    path.close_path();
    Some(path)
}

/// A rectangle with round corners, clockwise. It begins at the lower end of the first corner, or at
/// the other end on the upper edge.
pub(crate) fn rounded_rect_path(
    rect: LayoutRect,
    radii: &BorderRadius,
    begins_on_top: bool,
) -> BezPath {
    let (left, top) = (rect.min.x as f64, rect.min.y as f64);
    let (right, bottom) = (rect.max.x as f64, rect.max.y as f64);
    let vector = |radius: LayoutSize| Vec2::new(radius.width as f64, radius.height as f64);
    let (one, two) = (vector(radii.top_left), vector(radii.top_right));
    let (three, four) = (vector(radii.bottom_right), vector(radii.bottom_left));
    let mut corners = [
        (Point::new(left + one.x, top + one.y), one, 180f64),
        (Point::new(right - two.x, top + two.y), two, 270.),
        (Point::new(right - three.x, bottom - three.y), three, 0.),
        (Point::new(left + four.x, bottom - four.y), four, 90.),
    ];
    let mut path = BezPath::new();
    if begins_on_top {
        path.move_to((left + one.x, top));
        corners.rotate_left(1);
    }
    for (center, radii, quarter) in corners {
        let quarter = quarter.to_radians();
        let start = center + Vec2::new(radii.x * quarter.cos(), radii.y * quarter.sin());
        if path.elements().is_empty() {
            path.move_to(start);
        } else {
            path.line_to(start);
        }
        if radii.x > 0. && radii.y > 0. {
            let arc = Arc::new(center, radii, quarter, 90f64.to_radians(), 0.);
            arc.to_cubic_beziers(TOLERANCE, |one, two, end| path.curve_to(one, two, end));
        }
    }
    path
}

/// One corner with a `corner-shape`, as if it was the upper left one of a box at the origin: a line
/// from the left edge to the upper one. The box is larger by `outwards`, or smaller.
/// <https://drafts.csswg.org/css-borders-4/#corner-shaping>
fn shaped_corner(size: LayoutSize, curvature: f32, outwards: LayoutVector2D) -> Vec<LayoutPoint> {
    let (left, top) = (-outwards.x, -outwards.y);
    if size.width <= 0. || size.height <= 0. {
        return vec![LayoutPoint::new(left, top)];
    }
    /// From here on, nobody can see a difference to a right angle.
    const SHARP: f32 = 8.;
    if curvature <= -SHARP {
        let (right, bottom) = (size.width + left, size.height + top);
        return vec![
            LayoutPoint::new(left, bottom),
            LayoutPoint::new(right, bottom),
            LayoutPoint::new(right, top),
        ];
    }
    // At least as round as a circle: the corner of the other box is one like this.
    let is_scaled = curvature >= 1.;
    let (width, height) = if is_scaled {
        let other = |size: f32, outwards: f32| (size + outwards).max(0.);
        (
            other(size.width, outwards.x),
            other(size.height, outwards.y),
        )
    } else {
        (size.width, size.height)
    };
    if width <= 0. || height <= 0. || curvature >= SHARP {
        return vec![LayoutPoint::new(left, top)];
    }
    let exponent = 2. / 2f32.powf(curvature.abs());
    let count = ((width.max(height).sqrt() * 4.) as usize).clamp(8, 64);
    let mut points: Vec<_> = (0..=count)
        .map(|index| {
            let angle = std::f32::consts::FRAC_PI_2 * index as f32 / count as f32;
            // The ends are exact, so that the edges are straight.
            let (sin, cos) = match index {
                0 => (0., 1.),
                index if index == count => (1., 0.),
                _ => angle.sin_cos(),
            };
            let (sin, cos) = (sin.powf(exponent), cos.powf(exponent));
            if curvature >= 0. {
                LayoutPoint::new(width * (1. - cos), height * (1. - sin))
            } else {
                LayoutPoint::new(width * sin, height * cos)
            }
        })
        .collect();
    if is_scaled {
        for point in &mut points {
            *point += LayoutVector2D::new(left, top);
        }
        return points;
    }
    if outwards == LayoutVector2D::zero() {
        return points;
    }
    // Other corners keep their distance from the edge of the box everywhere.
    let direction = |from: LayoutPoint, to: LayoutPoint| (to - from).normalize();
    let moved: Vec<_> = (0..points.len())
        .map(|index| {
            let before = points[index.saturating_sub(1)];
            let after = points[(index + 1).min(points.len() - 1)];
            let along = direction(before, after);
            points[index] + LayoutVector2D::new(along.y * outwards.x, -along.x * outwards.y)
        })
        .collect();
    points = moved;
    // The line has to reach the edges of a larger box.
    let first = points[0];
    let along = direction(points[1], first);
    if first.x > left && along.x < 0. {
        points.insert(0, first + along * ((first.x - left) / -along.x));
    }
    let last = points[points.len() - 1];
    let along = direction(points[points.len() - 2], last);
    if last.y > top && along.y < 0. {
        points.push(last + along * ((last.y - top) / -along.y));
    }
    points
}

/// What of a closed line is inside of a rectangle.
fn cut_to_rect(mut line: Vec<LayoutPoint>, rect: LayoutRect) -> Vec<LayoutPoint> {
    let edges: [&dyn Fn(LayoutPoint) -> f32; 4] = [
        &|point| point.x - rect.min.x,
        &|point| rect.max.x - point.x,
        &|point| point.y - rect.min.y,
        &|point| rect.max.y - point.y,
    ];
    for distance in edges {
        if line.iter().all(|point| distance(*point) >= 0.) {
            continue;
        }
        let mut inside = Vec::with_capacity(line.len() + 4);
        for (index, &point) in line.iter().enumerate() {
            let previous = line[(index + line.len() - 1) % line.len()];
            let (from, to) = (distance(previous), distance(point));
            if (from >= 0.) != (to >= 0.) {
                inside.push(previous + (point - previous) * (from / (from - to)));
            }
            if to >= 0. {
                inside.push(point);
            }
        }
        line = inside;
    }
    line
}

/// The `corner-shape` of the corners of a box: upper left, upper right, lower right, lower left.
pub(crate) type CornerShapes = [f32; 4];

impl Outline {
    /// The outline of a box whose corners are not all round. The box is larger by `outwards`, or
    /// smaller where that is negative.
    pub(crate) fn of_shaped_rect(
        rect: LayoutRect,
        radii: &BorderRadius,
        shapes: &CornerShapes,
        outwards: LayoutSideOffsets,
    ) -> Self {
        let outer = LayoutRect::new(
            LayoutPoint::new(rect.min.x - outwards.left, rect.min.y - outwards.top),
            LayoutPoint::new(rect.max.x + outwards.right, rect.max.y + outwards.bottom),
        );
        if outer.is_empty() {
            return Self {
                lines: Vec::new(),
                is_even_odd: false,
            };
        }
        let corners = [
            (radii.top_left, outwards.left, outwards.top),
            (radii.top_right, outwards.right, outwards.top),
            (radii.bottom_right, outwards.right, outwards.bottom),
            (radii.bottom_left, outwards.left, outwards.bottom),
        ];
        let mut line = Vec::new();
        for (index, (size, across, down)) in corners.into_iter().enumerate() {
            let is_right = index == 1 || index == 2;
            let is_lower = index >= 2;
            let corner = shaped_corner(size, shapes[index], LayoutVector2D::new(across, down));
            let place = |point: LayoutPoint| {
                LayoutPoint::new(
                    if is_right { rect.max.x - point.x } else { rect.min.x + point.x },
                    if is_lower { rect.max.y - point.y } else { rect.min.y + point.y },
                )
            };
            // Clockwise, so every second corner is the other way round.
            if index % 2 == 0 {
                line.extend(corner.into_iter().map(place));
            } else {
                line.extend(corner.into_iter().rev().map(place));
            }
        }
        line.dedup();
        let line = cut_to_rect(line, outer);
        Self {
            lines: if line.len() > 2 { vec![line] } else { Vec::new() },
            is_even_odd: false,
        }
    }

    /// The outline of a rectangle.
    pub(crate) fn of_rect(rect: LayoutRect) -> Self {
        Self {
            lines: vec![vec![
                rect.min,
                LayoutPoint::new(rect.max.x, rect.min.y),
                rect.max,
                LayoutPoint::new(rect.min.x, rect.max.y),
            ]],
            is_even_odd: false,
        }
    }

    /// What is inside of this one and outside of the other, where one contains the other.
    pub(crate) fn without(mut self, inner: Self) -> Self {
        self.lines.extend(inner.lines);
        self.is_even_odd = true;
        self
    }

    pub(crate) fn translate(mut self, by: LayoutVector2D) -> Self {
        for point in self.lines.iter_mut().flatten() {
            *point += by;
        }
        self
    }

    /// The outline of a `polygon()`, `path()` or `shape()` in a reference box. `zoom` counts for
    /// `path()`, whose numbers have no units.
    pub(crate) fn of_shape(shape: &BasicShape, reference: LayoutRect, zoom: f32) -> Option<Self> {
        let (path, fill) = path_of_shape(shape, reference, zoom)?;
        Some(Self::flatten(
            path,
            reference.min.to_vector(),
            fill == FillRule::Evenodd,
        ))
    }

    /// What a `<clipPath>` leaves of a box in this place.
    pub(crate) fn of_clip_path(clip_path: &DrawnClipPath, reference: LayoutRect, zoom: f32) -> Self {
        let scale = if clip_path.is_relative {
            Affine::scale_non_uniform(reference.width() as f64, reference.height() as f64)
        } else {
            Affine::scale(zoom as f64)
        };
        Self::flatten(
            scale * clip_path.outline.clone(),
            reference.min.to_vector(),
            clip_path.is_even_odd,
        )
    }

    /// The outline of a rectangle with round corners.
    pub(crate) fn of_rounded_rect(rect: LayoutRect, radii: &BorderRadius) -> Self {
        let path = rounded_rect_path(rect, radii, false);
        Self::flatten(path, LayoutVector2D::zero(), false)
    }

    fn flatten(path: BezPath, origin: LayoutVector2D, is_even_odd: bool) -> Self {
        let mut lines: Vec<Vec<LayoutPoint>> = Vec::new();
        let to_layout = |point: Point| LayoutPoint::new(point.x as f32, point.y as f32) + origin;
        kurbo::flatten(path, TOLERANCE, |element| match element {
            PathEl::MoveTo(point) => lines.push(vec![to_layout(point)]),
            PathEl::LineTo(point) => {
                if let Some(line) = lines.last_mut() {
                    line.push(to_layout(point));
                }
            },
            // What comes after this begins with a `MoveTo` again, see `Pen::draw`.
            _ => {},
        });
        lines.retain(|line| {
            line.len() > 2 &&
                line.iter()
                    .all(|point| point.x.is_finite() && point.y.is_finite())
        });
        Self { lines, is_even_odd }
    }

    pub(crate) fn bounds(&self) -> LayoutRect {
        LayoutRect::from_points(self.lines.iter().flatten())
    }

    /// The rectangle that this is, if it is one with upright edges.
    pub(crate) fn as_rect(&self) -> Option<LayoutRect> {
        let [line] = &*self.lines else {
            return None;
        };
        let corners = match &**line {
            [first, corners @ .., last] if corners.len() == 3 && first == last => &line[..4],
            line if line.len() == 4 => line,
            _ => return None,
        };
        let starts_across = corners[0].y == corners[1].y;
        let is_upright = (0..4).all(|index| {
            let (one, other) = (corners[index], corners[(index + 1) % 4]);
            if starts_across == (index % 2 == 0) {
                one.y == other.y
            } else {
                one.x == other.x
            }
        });
        is_upright.then(|| self.bounds())
    }

    fn edges(&self) -> impl Iterator<Item = (LayoutPoint, LayoutPoint)> {
        self.lines.iter().flat_map(|line| {
            line.iter()
                .copied()
                .zip(line.iter().copied().cycle().skip(1))
        })
    }

    pub(crate) fn contains(&self, point: LayoutPoint) -> bool {
        let mut winding = 0;
        for (from, to) in self.edges() {
            if (from.y <= point.y) == (to.y <= point.y) {
                continue;
            }
            let x = from.x + (point.y - from.y) / (to.y - from.y) * (to.x - from.x);
            if x > point.x {
                winding += if to.y > from.y { 1 } else { -1 };
            }
        }
        if self.is_even_odd {
            winding % 2 != 0
        } else {
            winding != 0
        }
    }

    /// The smallest and the largest x coordinate between two heights, if the outline is there.
    pub(crate) fn extent_between(&self, top: f32, bottom: f32) -> Option<(f32, f32)> {
        let mut extent: Option<(f32, f32)> = None;
        for (from, to) in self.edges() {
            let (upper, lower) = if from.y <= to.y {
                (from, to)
            } else {
                (to, from)
            };
            // An edge that only touches the strip takes no room in it.
            if lower.y <= top || upper.y >= bottom {
                continue;
            }
            let at = |y: f32| {
                let share = (y - upper.y) / (lower.y - upper.y);
                upper.x + share * (lower.x - upper.x)
            };
            let (one, other) = if upper.y == lower.y {
                (upper.x, lower.x)
            } else {
                (at(top.max(upper.y)), at(bottom.min(lower.y)))
            };
            let (least, most) = extent.unwrap_or((f32::MAX, f32::MIN));
            extent = Some((least.min(one).min(other), most.max(one).max(other)));
        }
        extent
    }
}

/// How the numbers in the commands of a path become CSS pixels.
struct Units<'a, Angle, AxisPlace, Place, Length> {
    along_x: &'a dyn Fn(&Length) -> f64,
    along_y: &'a dyn Fn(&Length) -> f64,
    place_x: &'a dyn Fn(&AxisPlace) -> f64,
    place_y: &'a dyn Fn(&AxisPlace) -> f64,
    place: &'a dyn Fn(&Place) -> Point,
    radius: &'a dyn Fn(&Length) -> f64,
    degrees: &'a dyn Fn(&Angle) -> f64,
}

impl<Angle, AxisPlace, Place, Length> Units<'_, Angle, AxisPlace, Place, Length> {
    fn vector(&self, pair: &CoordinatePair<Length>) -> Vec2 {
        Vec2::new((self.along_x)(&pair.x), (self.along_y)(&pair.y))
    }

    fn end(&self, end: &CommandEndPoint<Place, Length>, current: Point) -> Point {
        match end {
            CommandEndPoint::ToPosition(place) => (self.place)(place),
            CommandEndPoint::ByCoordinate(by) => current + self.vector(by),
        }
    }

    fn control(&self, control: &ControlPoint<Place, Length>, start: Point, end: Point) -> Point {
        match control {
            ControlPoint::Absolute(place) => (self.place)(place),
            ControlPoint::Relative(relative) => {
                let from = match relative.reference {
                    ControlReference::Start => start,
                    ControlReference::End => end,
                    ControlReference::Origin => Point::ORIGIN,
                };
                from + self.vector(&relative.coord)
            },
        }
    }
}

#[derive(Default)]
struct Pen {
    path: BezPath,
    current: Point,
    start: Point,
    /// Whether the last command closed the line.
    is_closed: bool,
    /// The last control point, if the last command was a curve of this kind.
    cubic: Option<Point>,
    quadratic: Option<Point>,
}

impl Pen {
    fn draw<Angle, AxisPlace, Place, Length>(
        &mut self,
        command: &GenericShapeCommand<Angle, AxisPlace, Place, Length>,
        units: &Units<'_, Angle, AxisPlace, Place, Length>,
    ) {
        use GenericShapeCommand::*;

        let from = self.current;
        let last_cubic = self.cubic.take();
        let last_quadratic = self.quadratic.take();
        let reflect =
            |control: Option<Point>| control.map_or(from, |control| from + (from - control));
        if self.is_closed && !matches!(command, Move { .. } | Close) {
            self.path.move_to(from);
        }
        self.is_closed = false;
        match command {
            Move { point } => {
                self.current = units.end(point, from);
                self.start = self.current;
                self.path.move_to(self.current);
            },
            Line { point } => {
                self.current = units.end(point, from);
                self.path.line_to(self.current);
            },
            HLine { x } => {
                self.current.x = match x {
                    AxisEndPoint::ToPosition(place) => (units.place_x)(place),
                    AxisEndPoint::ByCoordinate(by) => from.x + (units.along_x)(by),
                };
                self.path.line_to(self.current);
            },
            VLine { y } => {
                self.current.y = match y {
                    AxisEndPoint::ToPosition(place) => (units.place_y)(place),
                    AxisEndPoint::ByCoordinate(by) => from.y + (units.along_y)(by),
                };
                self.path.line_to(self.current);
            },
            CubicCurve {
                point,
                control1,
                control2,
            } => {
                self.current = units.end(point, from);
                let one = units.control(control1, from, self.current);
                let two = units.control(control2, from, self.current);
                self.path.curve_to(one, two, self.current);
                self.cubic = Some(two);
            },
            SmoothCubic { point, control2 } => {
                self.current = units.end(point, from);
                let two = units.control(control2, from, self.current);
                self.path.curve_to(reflect(last_cubic), two, self.current);
                self.cubic = Some(two);
            },
            QuadCurve { point, control1 } => {
                self.current = units.end(point, from);
                let control = units.control(control1, from, self.current);
                self.path.quad_to(control, self.current);
                self.quadratic = Some(control);
            },
            SmoothQuad { point } => {
                self.current = units.end(point, from);
                let control = reflect(last_quadratic);
                self.path.quad_to(control, self.current);
                self.quadratic = Some(control);
            },
            Arc {
                point,
                radii,
                arc_sweep,
                arc_size,
                rotate,
            } => {
                self.current = units.end(point, from);
                let across = (units.radius)(&radii.rx).abs();
                let down = radii
                    .ry
                    .as_ref()
                    .map_or(across, |radius| (units.radius)(radius).abs());
                let arc = SvgArc {
                    from,
                    to: self.current,
                    radii: Vec2::new(across, down),
                    x_rotation: (units.degrees)(rotate).to_radians(),
                    large_arc: *arc_size == ArcSize::Large,
                    sweep: *arc_sweep == ArcSweep::Cw,
                };
                match kurbo::Arc::from_svg_arc(&arc) {
                    Some(arc) => arc.to_cubic_beziers(TOLERANCE, |one, two, end| {
                        self.path.curve_to(one, two, end)
                    }),
                    None => self.path.line_to(self.current),
                }
            },
            Close => {
                self.current = self.start;
                self.is_closed = true;
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outline(points: &[(f32, f32)]) -> Outline {
        Outline {
            lines: vec![
                points
                    .iter()
                    .map(|(x, y)| LayoutPoint::new(*x, *y))
                    .collect(),
            ],
            is_even_odd: false,
        }
    }

    #[test]
    fn triangle() {
        let triangle = outline(&[(0., 0.), (100., 0.), (0., 100.)]);
        assert!(triangle.contains(LayoutPoint::new(20., 20.)));
        assert!(!triangle.contains(LayoutPoint::new(80., 80.)));
        assert_eq!(triangle.as_rect(), None);
        assert_eq!(triangle.extent_between(50., 60.), Some((0., 50.)));
        assert_eq!(triangle.extent_between(100., 110.), None);
    }

    #[test]
    fn rectangle() {
        let rect = outline(&[(10., 0.), (10., 50.), (30., 50.), (30., 0.)]);
        let bounds = LayoutRect::new(LayoutPoint::new(10., 0.), LayoutPoint::new(30., 50.));
        assert_eq!(rect.as_rect(), Some(bounds));
        let closed = outline(&[(10., 0.), (10., 50.), (30., 50.), (30., 0.), (10., 0.)]);
        assert_eq!(closed.as_rect(), Some(bounds));
        // Two triangles that meet in the middle.
        let bow = outline(&[(10., 0.), (30., 50.), (10., 50.), (30., 0.)]);
        assert_eq!(bow.as_rect(), None);
    }
}
