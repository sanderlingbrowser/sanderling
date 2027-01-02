/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: the blurred shadows of shapes on a canvas.

use euclid::default::{Rect, Size2D};
use style::color::{AbsoluteColor, ColorSpace};

/// Larger ones cannot be told apart, and would only take time.
const LARGEST_DEVIATION: f64 = 150.;

/// A Gaussian blur, done by three averages in a row, as in
/// <https://drafts.fxtf.org/filter-effects/#feGaussianBlurElement>.
pub(crate) struct Blur {
    /// For each average: how many pixels, and how many of them are before the one in question.
    boxes: [(usize, usize); 3],
}

impl Blur {
    pub(crate) fn new(deviation: f64) -> Blur {
        let deviation = deviation.clamp(0., LARGEST_DEVIATION);
        let size = (deviation * 3. * (2. * std::f64::consts::PI).sqrt() / 4. + 0.5) as usize;
        let boxes = match (size, size % 2) {
            (0 | 1, _) => [(1, 0); 3],
            (_, 1) => [(size, size / 2); 3],
            _ => [
                (size, size / 2),
                (size, size / 2 - 1),
                (size + 1, size / 2),
            ],
        };
        Blur { boxes }
    }

    /// How far away from a pixel this reaches.
    pub(crate) fn reach(&self) -> usize {
        self.boxes.iter().map(|(size, _)| size / 2).sum()
    }

    /// Blurs each line of `source`, and turns lines into columns.
    pub(crate) fn blur_and_turn(&self, source: &[u16], size: Size2D<usize>) -> Vec<u16> {
        let (width, height) = (size.width, size.height);
        let mut turned = vec![0; source.len()];
        let mut line = vec![0; width];
        let mut next = vec![0; width];
        for (y, row) in source.chunks_exact(width).enumerate() {
            if row.iter().all(|value| *value == 0) {
                continue;
            }
            line.copy_from_slice(row);
            for (size, before) in self.boxes.into_iter().filter(|(size, _)| *size > 1) {
                let after = size - 1 - before;
                let mut sum: u32 = line.iter().take(after).map(|value| u32::from(*value)).sum();
                for (x, value) in next.iter_mut().enumerate() {
                    if let Some(entering) = line.get(x + after) {
                        sum += u32::from(*entering);
                    }
                    *value = (sum / size as u32) as u16;
                    if x >= before {
                        sum -= u32::from(line[x - before]);
                    }
                }
                std::mem::swap(&mut line, &mut next);
            }
            for (x, value) in line.iter().enumerate() {
                turned[x * height + y] = *value;
            }
        }
        turned
    }
}

/// The premultiplied RGBA pixels of the shadow of a shape. `part` is what is needed of it, in the
/// coordinates of the shape with [`Blur::reach`] around it.
pub(crate) fn shadow_pixels(
    shape: &[u8],
    shape_size: Size2D<usize>,
    blur: &Blur,
    part: Rect<usize>,
    color: &AbsoluteColor,
) -> Vec<u8> {
    let reach = blur.reach();
    let size = Size2D::new(shape_size.width + 2 * reach, shape_size.height + 2 * reach);
    let mut opacity = vec![0u16; size.width * size.height];
    for (y, row) in shape.chunks_exact(shape_size.width * 4).enumerate() {
        let start = (y + reach) * size.width + reach;
        for (to, pixel) in opacity[start..].iter_mut().zip(row.chunks_exact(4)) {
            *to = u16::from(pixel[3]) * 256;
        }
    }
    if reach > 0 {
        let turned = blur.blur_and_turn(&opacity, size);
        opacity = blur.blur_and_turn(&turned, Size2D::new(size.height, size.width));
    }

    let color = color.to_color_space(ColorSpace::Srgb);
    let [red, green, blue] = [0, 1, 2].map(|index| {
        let component = color.raw_components()[index].clamp(0., 1.);
        component * color.alpha
    });
    let mut pixels = Vec::with_capacity(part.size.width * part.size.height * 4);
    for y in part.min_y()..part.max_y() {
        let start = y * size.width + part.min_x();
        for opacity in &opacity[start..start + part.size.width] {
            let opacity = f32::from(*opacity) / 256.;
            let parts = [red, green, blue, color.alpha];
            pixels.extend(parts.map(|part| (part * opacity + 0.5) as u8));
        }
    }
    pixels
}

#[cfg(test)]
mod tests {
    use euclid::default::{Point2D, Rect, Size2D};
    use style::color::AbsoluteColor;

    use super::{Blur, shadow_pixels};

    fn opacities(blur: f64) -> (usize, Vec<u8>) {
        let blur = Blur::new(blur);
        let side = 20 + 2 * blur.reach();
        let pixels = shadow_pixels(
            &[255; 20 * 20 * 4],
            Size2D::new(20, 20),
            &blur,
            Rect::new(Point2D::zero(), Size2D::new(side, side)),
            &AbsoluteColor::srgb_legacy(255, 0, 0, 1.),
        );
        assert!(pixels.chunks(4).all(|pixel| pixel[0] == pixel[3]));
        (side, pixels.chunks(4).map(|pixel| pixel[3]).collect())
    }

    #[test]
    fn shadow_without_blur_is_the_shape() {
        assert_eq!(opacities(0.), (20, vec![255; 400]));
    }

    #[test]
    fn blur_is_even_on_all_sides_and_keeps_the_amount() {
        for deviation in [1., 1.5, 2., 3., 4.] {
            let (side, pixels) = opacities(deviation);
            let at = |x: usize, y: usize| pixels[y * side + x];
            for a in 0..side {
                for b in 0..side {
                    assert_eq!(at(a, b), at(b, a));
                    assert!(at(a, b).abs_diff(at(side - 1 - a, b)) <= 1);
                }
            }
            assert!(at(side / 2, side / 2) > 240);
            let sum: u32 = pixels.iter().map(|value| u32::from(*value)).sum();
            assert!(sum.abs_diff(400 * 255) < 3000, "{deviation}: {sum}");
        }
    }
}
