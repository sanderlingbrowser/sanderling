// Copyright 2018 the Resvg Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use crate::OptionLog;

pub struct Context {
    pub max_bbox: tiny_skia::IntRect,
}

pub fn render_nodes(
    parent: &usvg::Group,
    ctx: &Context,
    transform: tiny_skia::Transform,
    pixmap: &mut tiny_skia::PixmapMut,
) {
    render_nodes_clipped(parent, ctx, None, transform, pixmap);
}

pub fn render_node(
    node: &usvg::Node,
    ctx: &Context,
    transform: tiny_skia::Transform,
    pixmap: &mut tiny_skia::PixmapMut,
) {
    render_node_clipped(node, ctx, None, transform, pixmap);
}

fn render_nodes_clipped(
    parent: &usvg::Group,
    ctx: &Context,
    clip_rect: Option<tiny_skia::IntRect>,
    transform: tiny_skia::Transform,
    pixmap: &mut tiny_skia::PixmapMut,
) {
    for node in parent.children() {
        render_node_clipped(node, ctx, clip_rect, transform, pixmap);
    }
}

fn render_node_clipped(
    node: &usvg::Node,
    ctx: &Context,
    clip_rect: Option<tiny_skia::IntRect>,
    transform: tiny_skia::Transform,
    pixmap: &mut tiny_skia::PixmapMut,
) {
    match node {
        usvg::Node::Group(group) => {
            render_group_clipped(group, ctx, clip_rect, transform, pixmap);
        }
        usvg::Node::Path(path) => {
            crate::path::render(
                path,
                tiny_skia::BlendMode::SourceOver,
                ctx,
                clip_rect,
                transform,
                pixmap,
            );
        }
        usvg::Node::Image(image) => {
            debug_assert!(clip_rect.is_none());
            crate::image::render(image, transform, pixmap);
        }
        usvg::Node::Text(text) => {
            render_group_clipped(text.flattened(), ctx, clip_rect, transform, pixmap);
        }
    }
}

fn render_group_clipped(
    group: &usvg::Group,
    ctx: &Context,
    clip_rect: Option<tiny_skia::IntRect>,
    transform: tiny_skia::Transform,
    pixmap: &mut tiny_skia::PixmapMut,
) -> Option<()> {
    let transform = transform.pre_concat(group.transform());

    if !group.should_isolate() {
        render_nodes_clipped(group, ctx, clip_rect, transform, pixmap);
        return Some(());
    }

    if group.filters().is_empty() {
        return render_plain_group_clipped(group, ctx, clip_rect, transform, pixmap);
    }

    let sx = transform.sx.hypot(transform.ky);
    let sy = transform.kx.hypot(transform.sy);
    let rest = tiny_skia::Transform::from_row(
        transform.sx / sx,
        transform.ky / sx,
        transform.kx / sy,
        transform.sy / sy,
        0.0,
        0.0,
    );
    let inv_rest = rest.invert()?;

    let max_bbox = ctx.max_bbox.to_rect().transform(inv_rest)?.round_out()?;
    let (layer, ibbox) = render_layer(
        group,
        &Context { max_bbox },
        inv_rest.pre_concat(transform),
        Layer::default(),
    )?;

    let paint = tiny_skia::Paint {
        shader: tiny_skia::Pattern::new(
            layer.as_ref(),
            tiny_skia::SpreadMode::Pad,
            tiny_skia::FilterQuality::Bilinear,
            group.opacity().get(),
            tiny_skia::Transform::from_translate(ibbox.x() as f32, ibbox.y() as f32),
        ),
        blend_mode: convert_blend_mode(group.blend_mode()),
        anti_alias: true,
        ..tiny_skia::Paint::default()
    };
    let path = tiny_skia::PathBuilder::from_rect(ibbox.to_rect());
    pixmap.fill_path_clipped(
        &path,
        &paint,
        tiny_skia::FillRule::Winding,
        rest,
        None,
        clip_rect,
    );

    Some(())
}

/// Sanderling: renders an isolated group without filters. Its layer only covers what shows, and lies
/// on whole pixels, so it is put onto `pixmap` without the slow way that scales images.
fn render_plain_group_clipped(
    group: &usvg::Group,
    ctx: &Context,
    clip_rect: Option<tiny_skia::IntRect>,
    transform: tiny_skia::Transform,
    pixmap: &mut tiny_skia::PixmapMut,
) -> Option<()> {
    if group.opacity().to_u8() == 0 {
        return None;
    }
    let mut visible = tiny_skia::IntRect::from_xywh(0, 0, pixmap.width(), pixmap.height())?;
    if let Some(outer_clip) = clip_rect {
        visible = crate::geom::fit_to_rect(visible, outer_clip)?;
    }
    let clips = group
        .clip_path()
        .and_then(|clip| crate::clip::rectangles(clip, transform));
    if let Some(clips) = &clips {
        // Charts often clip what does not even reach the edge.
        let is_only_clipped = group.opacity() == usvg::Opacity::ONE
            && group.mask().is_none()
            && group.blend_mode() == usvg::BlendMode::Normal;
        let bbox = group.layer_bounding_box()?.transform(transform)?;
        if is_only_clipped
            && clips.iter().all(|clip| clip.contains(bbox))
            && !blends_with_backdrop(group)
        {
            render_nodes_clipped(group, ctx, clip_rect, transform, pixmap);
            return Some(());
        }
        for clip in clips {
            visible = crate::geom::fit_to_rect(visible, clip.visible()?)?;
        }
        // Sanderling: integer-aligned rectangular clip fast path — render directly into `pixmap`
        // with `clip_rect` instead of allocating an offscreen layer and running `draw_layer`.
        // Require >= 3px in both dimensions so tiny-skia's hairline clip inset never drops strokes.
        if is_only_clipped
            && visible.width() >= 3
            && visible.height() >= 3
            && clips.iter().all(|clip| clip.is_pixel_aligned())
            && !blends_with_backdrop(group)
            && !contains_images(group)
        {
            render_nodes_clipped(group, ctx, Some(visible), transform, pixmap);
            return Some(());
        }
    }

    let layer = Layer {
        // Paths that go beyond the edge of a pixmap get wrong soft edges there, so the layer is a bit
        // larger, just as it is around `bbox`.
        visible: Some(tiny_skia::IntRect::from_ltrb(
            visible.left() - 2,
            visible.top() - 2,
            visible.right().checked_add(2)?,
            visible.bottom().checked_add(2)?,
        )?),
        is_clipped_later: clips.is_some(),
    };
    let (mut layer, ibbox) = render_layer(group, ctx, transform, layer)?;
    for clip in clips.iter().flatten() {
        clip.clip(ibbox, &mut layer);
    }
    if group.blend_mode() == usvg::BlendMode::Normal {
        draw_layer(&layer, ibbox, group.opacity(), clip_rect, pixmap);
        return Some(());
    }
    let paint = tiny_skia::PixmapPaint {
        opacity: group.opacity().get(),
        blend_mode: convert_blend_mode(group.blend_mode()),
        quality: tiny_skia::FilterQuality::Bilinear,
    };
    let identity = tiny_skia::Transform::identity();
    pixmap.draw_pixmap_clipped(
        ibbox.x(),
        ibbox.y(),
        layer.as_ref(),
        &paint,
        identity,
        None,
        clip_rect,
    );
    Some(())
}

/// Sanderling: whether any descendant is an image (which renders without `clip_rect`).
fn contains_images(group: &usvg::Group) -> bool {
    group.children().iter().any(|node| match node {
        usvg::Node::Image(_) => true,
        usvg::Node::Group(group) => contains_images(group),
        usvg::Node::Text(text) => contains_images(text.flattened()),
        usvg::Node::Path(_) => false,
    })
}

/// Whether something in this group looks different if the group has no layer of its own.
fn blends_with_backdrop(group: &usvg::Group) -> bool {
    group.children().iter().any(|node| match node {
        usvg::Node::Group(group) => {
            group.blend_mode() != usvg::BlendMode::Normal || blends_with_backdrop(group)
        }
        usvg::Node::Text(text) => blends_with_backdrop(text.flattened()),
        _ => false,
    })
}

/// Puts a layer onto `pixmap`.
fn draw_layer(
    layer: &tiny_skia::Pixmap,
    position: tiny_skia::IntRect,
    opacity: usvg::Opacity,
    clip_rect: Option<tiny_skia::IntRect>,
    pixmap: &mut tiny_skia::PixmapMut,
) -> Option<()> {
    /// The product of two numbers from 0 to 1, given as 0 to 255.
    fn multiply(a: u8, b: u8) -> u8 {
        let product = a as u32 * b as u32 + 128;
        ((product + (product >> 8)) >> 8) as u8
    }

    let opacity = opacity.to_u8();
    let mut size = tiny_skia::IntRect::from_xywh(0, 0, pixmap.width(), pixmap.height())?;
    if let Some(clip_rect) = clip_rect {
        size = crate::geom::fit_to_rect(size, clip_rect)?;
    }
    let shown = crate::geom::fit_to_rect(position, size)?;
    let length = shown.width() as usize * 4;
    let row_length = pixmap.width() as usize * 4;
    let start = shown.y() as usize * row_length + shown.x() as usize * 4;
    let layer_row_length = layer.width() as usize * 4;
    let layer_start = (shown.y() - position.y()) as usize * layer_row_length
        + (shown.x() - position.x()) as usize * 4;

    let rows = pixmap.data_mut()[start..].chunks_mut(row_length);
    let layer_rows = layer.data()[layer_start..].chunks(layer_row_length);
    for (row, layer) in rows.zip(layer_rows).take(shown.height() as usize) {
        for (below, above) in row[..length]
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(layer[..length].as_chunks::<4>().0)
        {
            if *above == [0; 4] {
                continue;
            }
            let above = if opacity == 255 {
                *above
            } else {
                above.map(|value| multiply(value, opacity))
            };
            let rest = 255 - above[3];
            if rest == 0 {
                *below = above;
                continue;
            }
            for (below, above) in below.iter_mut().zip(above) {
                *below = above.saturating_add(multiply(*below, rest));
            }
        }
    }
    Some(())
}

#[derive(Default)]
struct Layer {
    /// If given, the layer does not have to go beyond this.
    visible: Option<tiny_skia::IntRect>,
    /// Whether the caller applies the clip path.
    is_clipped_later: bool,
}

/// Renders an isolated group into a new layer, returning it and its position.
fn render_layer(
    group: &usvg::Group,
    ctx: &Context,
    transform: tiny_skia::Transform,
    layer: Layer,
) -> Option<(tiny_skia::Pixmap, tiny_skia::IntRect)> {
    let bbox = group.layer_bounding_box()?.transform(transform)?;

    let mut ibbox = if group.filters().is_empty() {
        // Convert group bbox into an integer one, expanding each side outwards by 2px
        // to make sure that anti-aliased pixels would not be clipped.
        tiny_skia::IntRect::from_xywh(
            (bbox.x().floor() as i32).checked_sub(2)?,
            (bbox.y().floor() as i32).checked_sub(2)?,
            (bbox.width().ceil() as u32).checked_add(4)?,
            (bbox.height().ceil() as u32).checked_add(4)?,
        )?
    } else {
        // The bounding box for groups with filters is special and should not be expanded by 2px,
        // because it's already acting as a clipping region.
        let bbox = tiny_skia::IntRect::from_xywh(
            bbox.x().floor() as i32,
            bbox.y().floor() as i32,
            bbox.width().ceil().max(1.0) as u32,
            bbox.height().ceil().max(1.0) as u32,
        )?;
        // Make sure our filter region is not bigger than 4x the canvas size.
        // This is required mainly to prevent huge filter regions that would tank the performance.
        // It should not affect the final result in any way.
        crate::geom::fit_to_rect(bbox, ctx.max_bbox)?
    };

    // Make sure our layer is not bigger than 4x the canvas size.
    // This is required to prevent huge layers.
    if group.filters().is_empty() {
        ibbox = crate::geom::fit_to_rect(ibbox, ctx.max_bbox)?;
    }
    if let Some(visible) = layer.visible {
        ibbox = crate::geom::fit_to_rect(ibbox, visible)?;
    }

    let shift_ts = {
        // Original shift.
        let mut dx = bbox.x();
        let mut dy = bbox.y();

        // Account for subpixel positioned layers.
        dx -= bbox.x() - ibbox.x() as f32;
        dy -= bbox.y() - ibbox.y() as f32;

        tiny_skia::Transform::from_translate(-dx, -dy)
    };

    let transform = shift_ts.pre_concat(transform);

    let mut sub_pixmap = tiny_skia::Pixmap::new(ibbox.width(), ibbox.height())
        .log_none(|| log::warn!("Failed to allocate a group layer for: {:?}.", ibbox))?;

    render_nodes(group, ctx, transform, &mut sub_pixmap.as_mut());

    if !group.filters().is_empty() {
        for filter in group.filters() {
            crate::filter::apply(filter, transform, &mut sub_pixmap);
        }
    }

    if let Some(clip_path) = group.clip_path()
        && !layer.is_clipped_later
    {
        crate::clip::apply(clip_path, transform, &mut sub_pixmap);
    }

    if let Some(mask) = group.mask() {
        crate::mask::apply(mask, ctx, transform, &mut sub_pixmap);
    }

    Some((sub_pixmap, ibbox))
}

pub fn convert_blend_mode(mode: usvg::BlendMode) -> tiny_skia::BlendMode {
    match mode {
        usvg::BlendMode::Normal => tiny_skia::BlendMode::SourceOver,
        usvg::BlendMode::Multiply => tiny_skia::BlendMode::Multiply,
        usvg::BlendMode::Screen => tiny_skia::BlendMode::Screen,
        usvg::BlendMode::Overlay => tiny_skia::BlendMode::Overlay,
        usvg::BlendMode::Darken => tiny_skia::BlendMode::Darken,
        usvg::BlendMode::Lighten => tiny_skia::BlendMode::Lighten,
        usvg::BlendMode::ColorDodge => tiny_skia::BlendMode::ColorDodge,
        usvg::BlendMode::ColorBurn => tiny_skia::BlendMode::ColorBurn,
        usvg::BlendMode::HardLight => tiny_skia::BlendMode::HardLight,
        usvg::BlendMode::SoftLight => tiny_skia::BlendMode::SoftLight,
        usvg::BlendMode::Difference => tiny_skia::BlendMode::Difference,
        usvg::BlendMode::Exclusion => tiny_skia::BlendMode::Exclusion,
        usvg::BlendMode::Hue => tiny_skia::BlendMode::Hue,
        usvg::BlendMode::Saturation => tiny_skia::BlendMode::Saturation,
        usvg::BlendMode::Color => tiny_skia::BlendMode::Color,
        usvg::BlendMode::Luminosity => tiny_skia::BlendMode::Luminosity,
        usvg::BlendMode::PlusLighter => tiny_skia::BlendMode::Plus,
    }
}

#[cfg(test)]
mod tests {

    // Derived from https://github.com/servo/servo/issues/42258.
    #[test]
    fn filter_bbox_outside_int_rect() {
        let svg = r#"<svg filter="url(#f)"><filter id="f" x="2em"><feFlood/></filter><path d="M0 0H1e8V1"/></svg>"#;
        let tree = usvg::Tree::from_str(svg, &usvg::Options::default()).unwrap();
        let mut pixmap = tiny_skia::Pixmap::new(1, 1).unwrap();

        // Just make sure we don't panic.
        crate::render(
            &tree,
            tiny_skia::Transform::identity(),
            &mut pixmap.as_mut(),
        );
    }
}
