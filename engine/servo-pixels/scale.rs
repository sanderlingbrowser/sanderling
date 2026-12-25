/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: scales pictures row by row.
//!
//! `image::imageops::resize` first scales the whole picture vertically into a second picture
//! of four floats a pixel, which takes 16 bytes for each pixel of the old width and the new
//! height. This does the same arithmetic in the same order, so the results are the same to
//! the bit, but keeps only one row of floats.

use std::f32::consts::PI;
use std::ops::Range;

use euclid::default::Size2D;

use crate::FilterQuality;

/// The filter's weight at a distance from its centre.
fn weight(quality: FilterQuality, x: f32) -> f32 {
    fn sinc(t: f32) -> f32 {
        let a = t * PI;
        if t == 0.0 { 1.0 } else { a.sin() / a }
    }
    match quality {
        FilterQuality::None => 1.0,
        FilterQuality::Low => (1.0 - x.abs()).max(0.0),
        // Catmull-Rom, the cubic spline with B = 0 and C = 0.5.
        FilterQuality::Medium => {
            let a = x.abs();
            let k = if a < 1.0 {
                9.0 * a.powi(3) + -15.0 * a.powi(2) + 6.0
            } else if a < 2.0 {
                -3.0 * a.powi(3) + 15.0 * a.powi(2) + -24.0 * a + 12.0
            } else {
                0.0
            };
            k / 6.0
        },
        // Lanczos with three lobes.
        FilterQuality::High => {
            if x.abs() < 3.0 {
                sinc(x) * sinc(x / 3.0)
            } else {
                0.0
            }
        },
    }
}

/// How far the filter reaches from its centre, in pixels of the smaller picture.
fn support(quality: FilterQuality) -> f32 {
    match quality {
        FilterQuality::None => 0.0,
        FilterQuality::Low => 1.0,
        FilterQuality::Medium => 2.0,
        FilterQuality::High => 3.0,
    }
}

/// Finds which of `old_length` pixels make up pixel `index` of `new_length`, and how much
/// each of them counts.
fn find_weights(
    index: u32,
    old_length: u32,
    new_length: u32,
    quality: FilterQuality,
    weights: &mut Vec<f32>,
) -> Range<usize> {
    let ratio = old_length as f32 / new_length as f32;
    let scale = ratio.max(1.0);
    let reach = support(quality) * scale;
    let centre = (index as f32 + 0.5) * ratio;
    let old_length = i64::from(old_length);
    let start = ((centre - reach).floor() as i64).clamp(0, old_length - 1);
    let end = ((centre + reach).ceil() as i64).clamp(start + 1, old_length);

    let centre = centre - 0.5;
    let first = weights.len();
    weights.extend((start..end).map(|i| weight(quality, (i as f32 - centre) / scale)));
    let sum = weights[first..].iter().fold(0.0, |sum, weight| sum + weight);
    for weight in &mut weights[first..] {
        *weight /= sum;
    }
    start as usize..end as usize
}

pub(crate) fn scale_rgba8_image(
    size: Size2D<u32>,
    pixels: &[u8],
    required_size: Size2D<u32>,
    quality: FilterQuality,
) -> Option<Vec<u8>> {
    let old_row_length = size.width as usize * 4;
    let new_row_length = required_size.width as usize * 4;
    let length = old_row_length.checked_mul(size.height as usize)?;
    let new_length = new_row_length.checked_mul(required_size.height as usize)?;
    let pixels = pixels.get(..length)?;
    if size == required_size {
        return Some(pixels.to_vec());
    }
    let mut output = vec![0; new_length];
    if length == 0 || new_length == 0 {
        return Some(output);
    }

    // The weights for all columns, one after the other. They are the same in each row.
    let mut column_weights = Vec::new();
    let columns: Vec<_> = (0..required_size.width)
        .map(|x| {
            let first = column_weights.len();
            let columns = find_weights(
                x,
                size.width,
                required_size.width,
                quality,
                &mut column_weights,
            );
            (columns, first..column_weights.len())
        })
        .collect();

    let mut row = vec![0.0f32; old_row_length];
    let mut row_weights = Vec::new();
    for (y, output_row) in output.chunks_exact_mut(new_row_length).enumerate() {
        row_weights.clear();
        let rows = find_weights(
            y as u32,
            size.height,
            required_size.height,
            quality,
            &mut row_weights,
        );
        row.fill(0.0);
        for (old_row, weight) in rows.zip(&row_weights) {
            let old_row = &pixels[old_row * old_row_length..][..old_row_length];
            for (sum, value) in row.iter_mut().zip(old_row) {
                *sum += f32::from(*value) * weight;
            }
        }

        for (output_pixel, (columns, weights)) in output_row.chunks_exact_mut(4).zip(&columns) {
            let mut sums = [0.0f32; 4];
            let old_pixels = row[columns.start * 4..columns.end * 4].chunks_exact(4);
            for (old_pixel, weight) in old_pixels.zip(&column_weights[weights.clone()]) {
                for (sum, value) in sums.iter_mut().zip(old_pixel) {
                    *sum += value * weight;
                }
            }
            for (output_value, sum) in output_pixel.iter_mut().zip(sums) {
                *output_value = sum.clamp(0.0, 255.0).round() as u8;
            }
        }
    }
    Some(output)
}
