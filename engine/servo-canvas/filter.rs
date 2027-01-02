/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: `context.filter`, for what is drawn on a canvas. All pixels here are
//! premultiplied RGBA.

use euclid::default::{Point2D, Rect, Size2D};
use servo_canvas_traits::canvas::CanvasFilter;

use crate::shadow::{Blur, shadow_pixels};

/// How far away from a pixel these filters can put something.
pub(crate) fn reach(filters: &[CanvasFilter]) -> f64 {
    filters
        .iter()
        .map(|filter| match filter {
            CanvasFilter::Blur(deviation) => Blur::new(*deviation).reach() as f64,
            CanvasFilter::Colors(_) => 0.,
            CanvasFilter::DropShadow {
                offset_x,
                offset_y,
                deviation,
                ..
            } => Blur::new(*deviation).reach() as f64 + offset_x.abs().max(offset_y.abs()).ceil(),
        })
        .sum()
}

pub(crate) fn apply(filters: &[CanvasFilter], pixels: &mut Vec<u8>, size: Size2D<usize>) {
    for filter in filters {
        match filter {
            CanvasFilter::Blur(deviation) => blur(pixels, size, &Blur::new(*deviation)),
            CanvasFilter::Colors(matrix) => change_colors(pixels, matrix),
            CanvasFilter::DropShadow {
                offset_x,
                offset_y,
                deviation,
                color,
            } => {
                let blur = Blur::new(*deviation);
                let start = Point2D::new(blur.reach(), blur.reach());
                let shadow = shadow_pixels(pixels, size, &blur, Rect::new(start, size), color);
                let offset = (offset_x.round() as isize, offset_y.round() as isize);
                draw_below(pixels, &shadow, size, offset);
            },
        }
    }
}

fn blur(pixels: &mut [u8], size: Size2D<usize>, blur: &Blur) {
    if blur.reach() == 0 {
        return;
    }
    for channel in 0..4 {
        let values: Vec<u16> = pixels
            .chunks_exact(4)
            .map(|pixel| u16::from(pixel[channel]) * 256)
            .collect();
        let turned = blur.blur_and_turn(&values, size);
        let values = blur.blur_and_turn(&turned, Size2D::new(size.height, size.width));
        for (pixel, value) in pixels.chunks_exact_mut(4).zip(values) {
            pixel[channel] = ((u32::from(value) + 128) / 256) as u8;
        }
    }
    // Rounding can leave a color stronger than its opacity.
    for pixel in pixels.chunks_exact_mut(4) {
        for channel in 0..3 {
            pixel[channel] = pixel[channel].min(pixel[3]);
        }
    }
}

/// The matrix is that of <https://drafts.fxtf.org/filter-effects/#feColorMatrixElement>.
fn change_colors(pixels: &mut [u8], matrix: &[f32; 20]) {
    let mut last = ([0; 4], [0; 4]);
    for pixel in pixels.chunks_exact_mut(4) {
        let before = [pixel[0], pixel[1], pixel[2], pixel[3]];
        if before[3] == 0 {
            // None of the filters that CSS has makes something out of nothing.
            continue;
        }
        if before != last.0 {
            let alpha = f32::from(before[3]) / 255.;
            let color = [0, 1, 2].map(|channel| f32::from(before[channel]) / 255. / alpha);
            let after = |row: usize| {
                let row = &matrix[row * 5..row * 5 + 5];
                let sum = row[0] * color[0] + row[1] * color[1] + row[2] * color[2];
                (sum + row[3] * alpha + row[4]).clamp(0., 1.)
            };
            let new_alpha = after(3);
            let part = |value: f32| (value * 255. + 0.5) as u8;
            last = (
                before,
                [
                    part(after(0) * new_alpha),
                    part(after(1) * new_alpha),
                    part(after(2) * new_alpha),
                    part(new_alpha),
                ],
            );
        }
        pixel.copy_from_slice(&last.1);
    }
}

fn draw_below(pixels: &mut [u8], below: &[u8], size: Size2D<usize>, offset: (isize, isize)) {
    let (width, height) = (size.width as isize, size.height as isize);
    for y in 0..height {
        for x in 0..width {
            let (from_x, from_y) = (x - offset.0, y - offset.1);
            if from_x < 0 || from_y < 0 || from_x >= width || from_y >= height {
                continue;
            }
            let to = (y * width + x) as usize * 4;
            let from = (from_y * width + from_x) as usize * 4;
            let rest = 255 - u32::from(pixels[to + 3]);
            for channel in 0..4 {
                let added = (u32::from(below[from + channel]) * rest + 127) / 255;
                let value = &mut pixels[to + channel];
                *value = (u32::from(*value) + added).min(255) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use euclid::default::Size2D;
    use servo_canvas_traits::canvas::CanvasFilter;
    use style::color::AbsoluteColor;

    use super::apply;

    #[test]
    fn colors_are_changed_without_their_opacity() {
        let invert = [
            -1., 0., 0., 0., 1., 0., -1., 0., 0., 1., 0., 0., -1., 0., 1., 0., 0., 0., 1., 0.,
        ];
        let mut pixels = vec![255, 0, 0, 255, 0, 0, 0, 0, 128, 0, 0, 128];
        apply(
            &[CanvasFilter::Colors(invert)],
            &mut pixels,
            Size2D::new(3, 1),
        );
        assert_eq!(pixels, [0, 255, 255, 255, 0, 0, 0, 0, 0, 128, 128, 128]);
    }

    #[test]
    fn a_shadow_falls_below() {
        let shadow = CanvasFilter::DropShadow {
            offset_x: 1.,
            offset_y: 0.,
            deviation: 0.,
            color: AbsoluteColor::srgb_legacy(0, 0, 255, 1.),
        };
        let mut pixels = vec![255, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0];
        apply(&[shadow], &mut pixels, Size2D::new(3, 1));
        assert_eq!(pixels, [255, 0, 0, 255, 0, 0, 255, 255, 0, 0, 0, 0]);
    }

    #[test]
    fn a_blur_keeps_even_places() {
        let mut pixels = vec![200; 40 * 40 * 4];
        apply(&[CanvasFilter::Blur(2.)], &mut pixels, Size2D::new(40, 40));
        let middle = (20 * 40 + 20) * 4;
        assert!(
            pixels[middle..middle + 4]
                .iter()
                .all(|value| value.abs_diff(200) <= 1)
        );
        assert!(pixels[3] < 100);
    }
}
