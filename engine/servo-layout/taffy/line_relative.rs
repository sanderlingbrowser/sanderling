/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: grids whose lines run from top to bottom.
//!
//! Taffy only knows horizontal grids. It gets every grid as if its lines ran horizontally: x is the
//! place along the lines, counted from the side where text from left to right starts, and y is the
//! place across them, counted from the first row. What it answers is turned back here.

use app_units::Au;
use style::logical_geometry::WritingMode;

use crate::geom::{LogicalRect, LogicalSides, LogicalVec2, PhysicalRect, PhysicalSides};

pub(crate) fn line_relative_size<T>(size: taffy::Size<T>, mode: WritingMode) -> taffy::Size<T> {
    if mode.is_horizontal() {
        return size;
    }
    taffy::Size {
        width: size.height,
        height: size.width,
    }
}

pub(crate) fn line_relative_sides<T: Clone>(
    sides: taffy::Rect<T>,
    mode: WritingMode,
) -> taffy::Rect<T> {
    if mode.is_horizontal() {
        return sides;
    }
    let sides = PhysicalSides::new(sides.top, sides.right, sides.bottom, sides.left);
    let sides = LogicalSides::from_physical(&sides, mode);
    let (left, right) = if mode.is_bidi_ltr() {
        (sides.inline_start, sides.inline_end)
    } else {
        (sides.inline_end, sides.inline_start)
    };
    taffy::Rect {
        left,
        right,
        top: sides.block_start,
        bottom: sides.block_end,
    }
}

pub(crate) fn physical_sides<T: Clone>(
    sides: taffy::Rect<T>,
    mode: WritingMode,
) -> PhysicalSides<T> {
    if mode.is_horizontal() {
        return PhysicalSides::new(sides.top, sides.right, sides.bottom, sides.left);
    }
    let (inline_start, inline_end) = if mode.is_bidi_ltr() {
        (sides.left, sides.right)
    } else {
        (sides.right, sides.left)
    };
    LogicalSides {
        inline_start,
        inline_end,
        block_start: sides.top,
        block_end: sides.bottom,
    }
    .to_physical(mode)
}

/// The physical place of a rectangle that Taffy placed in a container of this size.
pub(crate) fn physical_rect(
    rect: PhysicalRect<Au>,
    mode: WritingMode,
    container_size: LogicalVec2<Au>,
) -> PhysicalRect<Au> {
    if mode.is_horizontal() {
        return rect;
    }
    let inline_start = if mode.is_bidi_ltr() {
        rect.origin.x
    } else {
        container_size.inline - rect.max_x()
    };
    LogicalRect {
        start_corner: LogicalVec2 {
            inline: inline_start,
            block: rect.origin.y,
        },
        size: LogicalVec2 {
            inline: rect.size.width,
            block: rect.size.height,
        },
    }
    .as_physical(mode, container_size)
}
