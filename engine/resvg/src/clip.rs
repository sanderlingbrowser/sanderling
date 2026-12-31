// Copyright 2019 the Resvg Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use crate::render::Context;

pub fn apply(
    clip: &usvg::ClipPath,
    transform: tiny_skia::Transform,
    pixmap: &mut tiny_skia::Pixmap,
) {
    let mut clip_pixmap = tiny_skia::Pixmap::new(pixmap.width(), pixmap.height()).unwrap();
    clip_pixmap.fill(tiny_skia::Color::BLACK);

    draw_children(
        clip.root(),
        tiny_skia::BlendMode::Clear,
        transform.pre_concat(clip.transform()),
        &mut clip_pixmap.as_mut(),
    );

    if let Some(clip) = clip.clip_path() {
        apply(clip, transform, pixmap);
    }

    let mut mask = tiny_skia::Mask::from_pixmap(clip_pixmap.as_ref(), tiny_skia::MaskType::Alpha);
    mask.invert();
    pixmap.apply_mask(&mask);
}

/// Sanderling: a rectangle along the edges of the pixels, as most clip paths are. Then the layer does
/// not have to be larger than that, and only its edges have to be made softer.
///
/// All numbers are quarters of a pixel, which is as exact as paths are drawn.
#[derive(Clone, Copy)]
pub struct Rectangle {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

impl Rectangle {
    /// The pixels that show at least in part.
    pub fn visible(&self) -> Option<tiny_skia::IntRect> {
        tiny_skia::IntRect::from_ltrb(
            self.left.div_euclid(4),
            self.top.div_euclid(4),
            (self.right + 3).div_euclid(4),
            (self.bottom + 3).div_euclid(4),
        )
    }

    /// Sanderling: whether all four edges lie on exact integer pixels (no quarter-pixel fading).
    pub fn is_pixel_aligned(&self) -> bool {
        (self.left | self.top | self.right | self.bottom) & 3 == 0
    }

    /// Whether nothing of `bbox` can be clipped, also not the soft edges and hairlines that go up to
    /// a pixel beyond it.
    pub fn contains(&self, bbox: tiny_skia::NonZeroRect) -> bool {
        bbox.left() >= (self.left as f32) / 4.0 + 2.0
            && bbox.top() >= (self.top as f32) / 4.0 + 2.0
            && bbox.right() <= (self.right as f32) / 4.0 - 2.0
            && bbox.bottom() <= (self.bottom as f32) / 4.0 - 2.0
    }

    /// Clips a layer that lies at `position`.
    pub fn clip(&self, position: tiny_skia::IntRect, layer: &mut tiny_skia::Pixmap) {
        /// How many quarters of a pixel lie between `start` and `end`.
        fn quarters(pixel: i32, start: i32, end: i32) -> u32 {
            ((pixel * 4 + 4).min(end) - (pixel * 4).max(start)).max(0) as u32
        }

        /// Keeps this many sixteenths.
        fn fade(pixel: &mut [u8; 4], sixteenths: u32) {
            *pixel = pixel.map(|value| ((value as u32 * sixteenths + 8) / 16) as u8);
        }

        // Fully covered columns, counted from the left of the layer.
        let column = |x: i32| (x - position.left()).clamp(0, position.width() as i32) as usize;
        let inner_left = column((self.left + 3).div_euclid(4));
        let inner_right = column(self.right.div_euclid(4)).max(inner_left);
        let width = position.width() as usize;
        let rows = layer
            .data_mut()
            .as_chunks_mut::<4>()
            .0
            .chunks_exact_mut(width);
        for (y, row) in (position.top()..).zip(rows) {
            let height = quarters(y, self.top, self.bottom);
            let mut clip = |columns: std::ops::Range<usize>| {
                for (x, pixel) in (position.left() + columns.start as i32..).zip(&mut row[columns])
                {
                    fade(pixel, height * quarters(x, self.left, self.right));
                }
            };
            if height == 4 {
                clip(0..inner_left);
                clip(inner_right..width);
            } else {
                clip(0..width);
            }
        }
    }
}

/// The rectangles that this clips to, if it is only made of such.
pub fn rectangles(
    clip: &usvg::ClipPath,
    transform: tiny_skia::Transform,
) -> Option<Vec<Rectangle>> {
    let mut rectangles = vec![];
    let mut next = Some(clip);
    while let Some(clip) = next {
        rectangles.push(rectangle(
            clip.root(),
            transform.pre_concat(clip.transform()),
        )?);
        next = clip.clip_path();
    }
    Some(rectangles)
}

fn rectangle(group: &usvg::Group, transform: tiny_skia::Transform) -> Option<Rectangle> {
    let path = match group.children() {
        [usvg::Node::Path(path)] => path,
        [usvg::Node::Group(group)] if group.clip_path().is_none() => {
            return rectangle(group, transform.pre_concat(group.transform()));
        }
        _ => return None,
    };
    if !path.is_visible()
        || !path.rendering_mode().use_shape_antialiasing()
        || !matches!(path.fill()?.paint(), usvg::Paint::Color(_))
        || transform.has_skew()
    {
        return None;
    }
    let bounds = path.data().bounds();
    if *path.data() != tiny_skia::PathBuilder::from_rect(bounds) {
        return None;
    }
    let bounds = bounds.transform(transform)?;
    let quarters = |value: f32| (value.abs() < 1e6).then(|| (value * 4.0).round() as i32);
    let rectangle = Rectangle {
        left: quarters(bounds.left())?,
        top: quarters(bounds.top())?,
        right: quarters(bounds.right())?,
        bottom: quarters(bounds.bottom())?,
    };
    (rectangle.left < rectangle.right && rectangle.top < rectangle.bottom).then_some(rectangle)
}

fn draw_children(
    parent: &usvg::Group,
    mode: tiny_skia::BlendMode,
    transform: tiny_skia::Transform,
    pixmap: &mut tiny_skia::PixmapMut,
) {
    for child in parent.children() {
        match child {
            usvg::Node::Path(path) => {
                if !path.is_visible() {
                    continue;
                }

                // We could use any values here. They will not be used anyway.
                let ctx = Context {
                    max_bbox: tiny_skia::IntRect::from_xywh(0, 0, 1, 1).unwrap(),
                };

                crate::path::fill_path(path, mode, &ctx, transform, pixmap);
            }
            usvg::Node::Text(text) => {
                draw_children(text.flattened(), mode, transform, pixmap);
            }
            usvg::Node::Group(group) => {
                let transform = transform.pre_concat(group.transform());

                if let Some(clip) = group.clip_path() {
                    // If a `clipPath` child also has a `clip-path`
                    // then we should render this child on a new canvas,
                    // clip it, and only then draw it to the `clipPath`.
                    clip_group(group, clip, transform, pixmap);
                } else {
                    draw_children(group, mode, transform, pixmap);
                }
            }
            _ => {}
        }
    }
}

fn clip_group(
    children: &usvg::Group,
    clip: &usvg::ClipPath,
    transform: tiny_skia::Transform,
    pixmap: &mut tiny_skia::PixmapMut,
) -> Option<()> {
    let mut clip_pixmap = tiny_skia::Pixmap::new(pixmap.width(), pixmap.height()).unwrap();

    draw_children(
        children,
        tiny_skia::BlendMode::SourceOver,
        transform,
        &mut clip_pixmap.as_mut(),
    );
    apply(clip, transform, &mut clip_pixmap);

    let mut paint = tiny_skia::PixmapPaint::default();
    paint.blend_mode = tiny_skia::BlendMode::Xor;
    pixmap.draw_pixmap(
        0,
        0,
        clip_pixmap.as_ref(),
        &paint,
        tiny_skia::Transform::identity(),
        None,
    );

    Some(())
}
