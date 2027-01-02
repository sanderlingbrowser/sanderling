/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: checkboxes and radio buttons, which layout draws itself, in any size and with the
//! `accent-color` of the page. With `appearance: none` they are boxes like all others.

use style::color::AbsoluteColor;
use style::computed_values::appearance::T as Appearance;
use style::properties::ComputedValues;
use style::values::computed::NativeWidget;
use style::values::generics::color::ColorOrAuto;
use webrender_api as wr;
use webrender_api::units::{LayoutPoint, LayoutRect, LayoutSize};

use super::paint_traversal::TraversalState;
use super::{BuilderForBoxFragment, DisplayListBuilder, rgba};

/// The line of a check mark in a square with sides of 1, and how wide it is.
const CHECK_MARK: [(f32, f32); 3] = [(0.22, 0.52), (0.42, 0.72), (0.79, 0.28)];
const CHECK_MARK_WIDTH: f32 = 0.14;

#[derive(Clone, Copy, PartialEq)]
enum State {
    Off,
    Checked,
    Mixed,
}

/// The color for parts of controls that `style` asks for.
pub(super) fn accent_color(style: &ComputedValues) -> Option<AbsoluteColor> {
    match &style.get_inherited_ui().accent_color {
        ColorOrAuto::Color(color) => Some(style.resolve_color(color)),
        ColorOrAuto::Auto => None,
    }
}

/// The color of a part of a control that follows `accent-color`.
pub(super) fn color_of_part(style: &ComputedValues) -> Option<AbsoluteColor> {
    (style.get_box()._servo_native_widget == NativeWidget::Accent)
        .then(|| accent_color(style))
        .flatten()
}

/// Whether this is a checkbox or a radio button that the page doesn't draw itself.
pub(crate) fn is_drawn_by_layout(style: &ComputedValues) -> bool {
    let box_style = style.get_box();
    !matches!(
        box_style._servo_native_widget,
        NativeWidget::None | NativeWidget::Accent
    ) && box_style.appearance != Appearance::None
}

fn distance_to_line(point: (f32, f32), start: (f32, f32), end: (f32, f32)) -> f32 {
    let along = (end.0 - start.0, end.1 - start.1);
    let to_point = (point.0 - start.0, point.1 - start.1);
    let length = along.0 * along.0 + along.1 * along.1;
    let share = ((to_point.0 * along.0 + to_point.1 * along.1) / length).clamp(0.0, 1.0);
    (to_point.0 - along.0 * share).hypot(to_point.1 - along.1 * share)
}

/// How much of each pixel in a row the check mark covers, in eighths, as pieces of equal pixels.
fn check_mark_row(row: usize, side: usize, mut piece: impl FnMut(usize, usize, u8)) {
    let size = side as f32;
    let points = CHECK_MARK.map(|(x, y)| (x * size, y * size));
    let half_width = CHECK_MARK_WIDTH * size / 2.0;
    let covered = |column: usize| {
        let point = (column as f32 + 0.5, row as f32 + 0.5);
        let distance = distance_to_line(point, points[0], points[1])
            .min(distance_to_line(point, points[1], points[2]));
        ((half_width + 0.5 - distance).clamp(0.0, 1.0) * 8.0).round() as u8
    };
    let mut start = 0;
    let mut current = covered(0);
    for column in 1..=side {
        let next = if column == side { 0 } else { covered(column) };
        if next != current || column == side {
            if current != 0 {
                piece(start, column, current);
            }
            start = column;
            current = next;
        }
    }
}

impl BuilderForBoxFragment<'_> {
    /// Draws the control that this is, if layout does so. Then it has no other background or border.
    pub(super) fn build_native_widget(
        &self,
        builder: &mut DisplayListBuilder,
        state: &TraversalState,
    ) -> bool {
        let style = self.fragment.style();
        let box_style = style.get_box();
        let (is_round, value, is_disabled) = match box_style._servo_native_widget {
            NativeWidget::None | NativeWidget::Accent => return false,
            NativeWidget::Checkbox => (false, State::Off, false),
            NativeWidget::CheckboxDisabled => (false, State::Off, true),
            NativeWidget::CheckboxChecked => (false, State::Checked, false),
            NativeWidget::CheckboxCheckedDisabled => (false, State::Checked, true),
            NativeWidget::CheckboxMixed => (false, State::Mixed, false),
            NativeWidget::CheckboxMixedDisabled => (false, State::Mixed, true),
            NativeWidget::Radio => (true, State::Off, false),
            NativeWidget::RadioDisabled => (true, State::Off, true),
            NativeWidget::RadioChecked => (true, State::Checked, false),
            NativeWidget::RadioCheckedDisabled => (true, State::Checked, true),
        };
        if box_style.appearance == Appearance::None {
            return false;
        }

        // The control is a square in the middle of its box, on whole pixels.
        let scale = builder.device_pixel_ratio.get();
        let bounds = self.border_rect;
        let side = (bounds.width().min(bounds.height()) * scale).round();
        if side < 1.0 {
            return true;
        }
        let left = ((bounds.min.x + bounds.max.x) / 2.0 * scale - side / 2.0).round();
        let top = ((bounds.min.y + bounds.max.y) / 2.0 * scale - side / 2.0).round();
        let square = |inset: f32| {
            LayoutRect::from_origin_and_size(
                LayoutPoint::new((left + inset) / scale, (top + inset) / scale),
                LayoutSize::splat((side - inset * 2.0) / scale),
            )
        };

        let is_dark = builder.is_dark(style);
        let gray = |level: f32, alpha| wr::ColorF::new(level, level, level, alpha);
        let field = if is_dark { gray(0.23, 1.0) } else { gray(1.0, 1.0) };
        let (edge, accent) = if is_disabled {
            (gray(0.46, 0.3), gray(if is_dark { 0.46 } else { 0.8 }, 1.0))
        } else {
            let accent = accent_color(style).unwrap_or_else(|| {
                let (red, green, blue) = if is_dark { (153, 200, 255) } else { (0, 117, 255) };
                AbsoluteColor::srgb_legacy(red, green, blue, 1.0)
            });
            (gray(if is_dark { 0.52 } else { 0.46 }, 1.0), rgba(accent))
        };
        // White, unless that would be hard to see.
        let accent_is_light = accent.r * 0.3 + accent.g * 0.59 + accent.b * 0.11 > 0.65;
        let mark = if accent_is_light && !is_disabled {
            gray(0.1, 1.0)
        } else {
            gray(1.0, 1.0)
        };

        // What is drawn, from the bottom to the top: a rectangle with round corners each, in
        // device pixels from the edge of the square.
        let line = scale.round().clamp(1.0, (side / 4.0).max(1.0));
        let corner = if is_round { side / 2.0 } else { 2.0 * scale };
        let mut shape = |inset: f32, color: wr::ColorF| {
            let bounds = square(inset);
            let radius = ((corner - inset).max(0.0) / scale).min(bounds.width() / 2.0);
            let half = bounds.width() / 2.0;
            let edge = wr::BorderSide {
                color,
                style: wr::BorderStyle::Solid,
            };
            let common = builder.common_properties(state, bounds, style);
            builder.wr().push_border(
                &common,
                bounds,
                wr::units::LayoutSideOffsets::new_all_same(half),
                wr::BorderDetails::Normal(wr::NormalBorder {
                    top: edge,
                    right: edge,
                    bottom: edge,
                    left: edge,
                    radius: wr::BorderRadius::uniform(radius),
                    do_aa: true,
                }),
            );
        };
        match (is_round, value) {
            (_, State::Off) => {
                shape(0.0, edge);
                shape(line, field);
            },
            (true, _) => {
                shape(0.0, accent);
                shape(line, field);
                shape((side * 0.23).round().max(line + 1.0), accent);
            },
            (false, _) => shape(0.0, accent),
        }

        if !is_round && value != State::Off {
            let mut piece = |x: (f32, f32), y: (f32, f32), alpha: f32| {
                let bounds = LayoutRect::new(
                    LayoutPoint::new((left + x.0) / scale, (top + y.0) / scale),
                    LayoutPoint::new((left + x.1) / scale, (top + y.1) / scale),
                );
                let common = builder.common_properties(state, bounds, style);
                builder
                    .wr()
                    .push_rect(&common, bounds, wr::ColorF { a: alpha, ..mark });
            };
            if value == State::Mixed {
                let height = (side * CHECK_MARK_WIDTH).round().max(1.0);
                let start = ((side - height) / 2.0).round();
                let margin = (side * 0.23).round();
                piece((margin, side - margin), (start, start + height), 1.0);
            } else {
                for row in 0..side as usize {
                    check_mark_row(row, side as usize, |start, end, alpha| {
                        piece(
                            (start as f32, end as f32),
                            (row as f32, row as f32 + 1.0),
                            alpha as f32 / 8.0,
                        )
                    });
                }
            }
        }
        builder.mark_is_paintable();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::check_mark_row;

    #[test]
    fn check_mark_has_two_arms() {
        let pieces = |row| {
            let mut all = Vec::new();
            check_mark_row(row, 26, |start, end, _| all.push((start, end)));
            all
        };
        assert!(pieces(0).is_empty());
        assert!(pieces(25).is_empty());
        // Halfway down, both arms are there, with a gap between them.
        let middle = pieces(14);
        assert!(middle.windows(2).any(|pair| pair[0].1 < pair[1].0));
        assert!(middle.iter().all(|(start, end)| start < end && *end <= 26));
    }
}
