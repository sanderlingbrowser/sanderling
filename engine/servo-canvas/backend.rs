/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use euclid::default::{Point2D, Rect, Size2D, Transform2D};
use paint_api::SerializableImageData;
use pixels::Snapshot;
use profile_traits::mem::ReportKind;
use servo_canvas_traits::canvas::{
    CompositionOptions, FillOrStrokeStyle, FillRule, LineOptions, Path, ShadowOptions, TextRun,
};
use webrender_api::ImageDescriptor;

use crate::canvas_data::Filter;

pub(crate) struct CanvasStoreSizesPerType {
    pub name: &'static str,
    pub size: usize,
    pub kind: ReportKind,
}

// This defines required methods for a DrawTarget. The prototypes are derived from the now-removed
// Azure backend's methods.
pub(crate) trait GenericDrawTarget {
    type SourceSurface;

    fn new(size: Size2D<u32>) -> Self;
    fn create_similar_draw_target(&self, size: &Size2D<i32>) -> Self;
    /// Added for Sanderling: clears the bitmap to transparent black and drops all clips in place,
    /// avoiding recreating backend resources when the canvas size is unchanged.
    fn reset(&mut self)
    where
        Self: Sized,
    {
        let size = self.get_size();
        *self = self.create_similar_draw_target(&size);
    }
    fn canvas_store_sizes(
        &self,
        ops: &mut malloc_size_of::MallocSizeOfOps,
    ) -> Option<Vec<CanvasStoreSizesPerType>>;

    fn clear_rect(&mut self, rect: &Rect<f32>, transform: Transform2D<f64>);
    fn copy_surface(
        &mut self,
        surface: Self::SourceSurface,
        source: Rect<i32>,
        destination: Point2D<i32>,
    );
    fn create_source_surface_from_data(&self, data: Snapshot) -> Option<Self::SourceSurface>;
    fn draw_surface(
        &mut self,
        surface: Self::SourceSurface,
        dest: Rect<f64>,
        source: Rect<f64>,
        filter: Filter,
        composition_options: CompositionOptions,
        transform: Transform2D<f64>,
    );
    fn draw_surface_with_shadow(
        &self,
        surface: Self::SourceSurface,
        dest: &Point2D<f32>,
        shadow_options: ShadowOptions,
        composition_options: CompositionOptions,
    );
    fn fill(
        &mut self,
        path: &Path,
        fill_rule: FillRule,
        style: FillOrStrokeStyle,
        composition_options: CompositionOptions,
        transform: Transform2D<f64>,
    );
    fn fill_text(
        &mut self,
        text_runs: Vec<TextRun>,
        style: FillOrStrokeStyle,
        composition_options: CompositionOptions,
        transform: Transform2D<f64>,
    );
    fn fill_rect(
        &mut self,
        rect: &Rect<f32>,
        style: FillOrStrokeStyle,
        composition_options: CompositionOptions,
        transform: Transform2D<f64>,
    );
    /// Added for Sanderling: fast path for filling a single full circle.
    fn fill_circle(
        &mut self,
        center: Point2D<f32>,
        radius: f32,
        style: FillOrStrokeStyle,
        composition_options: CompositionOptions,
        transform: Transform2D<f64>,
    ) {
        let mut path = Path::new();
        let _ = path.arc(
            center.x as f64,
            center.y as f64,
            radius as f64,
            0.0,
            std::f64::consts::TAU,
            false,
        );
        self.fill(&path, FillRule::Nonzero, style, composition_options, transform);
    }
    fn get_size(&self) -> Size2D<i32>;
    fn pop_clip(&mut self);
    fn push_clip(&mut self, path: &Path, fill_rule: FillRule, transform: Transform2D<f64>);
    fn push_clip_rect(&mut self, rect: &Rect<i32>);
    fn stroke(
        &mut self,
        path: &Path,
        style: FillOrStrokeStyle,
        line_options: LineOptions,
        composition_options: CompositionOptions,
        transform: Transform2D<f64>,
    );
    fn stroke_text(
        &mut self,
        text_runs: Vec<TextRun>,
        style: FillOrStrokeStyle,
        line_options: LineOptions,
        composition_options: CompositionOptions,
        transform: Transform2D<f64>,
    );
    fn stroke_rect(
        &mut self,
        rect: &Rect<f32>,
        style: FillOrStrokeStyle,
        line_options: LineOptions,
        composition_options: CompositionOptions,
        transform: Transform2D<f64>,
    );
    /// Added for Sanderling: fast path for stroking a single full circle.
    fn stroke_circle(
        &mut self,
        center: Point2D<f32>,
        radius: f32,
        style: FillOrStrokeStyle,
        line_options: LineOptions,
        composition_options: CompositionOptions,
        transform: Transform2D<f64>,
    ) {
        let mut path = Path::new();
        let _ = path.arc(
            center.x as f64,
            center.y as f64,
            radius as f64,
            0.0,
            std::f64::consts::TAU,
            false,
        );
        self.stroke(&path, style, line_options, composition_options, transform);
    }
    /// Added for Sanderling: puts a picture straight into the target, if drawing it means no more
    /// than that. Returns false if it has to be drawn.
    fn copy_snapshot(
        &mut self,
        _snapshot: &Snapshot,
        _dest: Rect<f64>,
        _composition_options: CompositionOptions,
        _transform: Transform2D<f64>,
    ) -> bool {
        false
    }
    fn surface(&mut self) -> Self::SourceSurface;
    fn image_descriptor_and_serializable_data(
        &mut self,
    ) -> (ImageDescriptor, SerializableImageData);
    fn snapshot(&mut self) -> Snapshot;
    /// Added for Sanderling: a copy of a part, which must lie inside the target.
    fn snapshot_of(&mut self, rect: Rect<u32>) -> Snapshot {
        self.snapshot().get_rect(rect)
    }
}

/// A version of the `Into<T>` trait from the standard library that can be used
/// to convert between two types that are not defined in the canvas crate.
pub(crate) trait Convert<T> {
    fn convert(self) -> T;
}
