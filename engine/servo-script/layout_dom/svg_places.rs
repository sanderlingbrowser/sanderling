/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: how the units of an inline `<svg>`, and of the elements in it, become those of the
//! page. Layout needs this for the HTML inside a `<foreignObject>`. Matrices are as in CSS: a, b,
//! c, d, e, f.

use kurbo::Affine;
use net_traits::image_cache::SvgFit;
use style::properties::ComputedValues;

use crate::dom::svg::geometry::matrix_of_attribute;
use crate::dom::svg::inline_svg::css_transform;
use crate::dom::svg::svgsvgelement::{fit_from_attribute, fit_view_box, view_box_from_attribute};

/// What the attributes `viewBox` and `preserveAspectRatio` of an `<svg>` say.
#[derive(Clone, Copy, Debug)]
pub struct SvgViewBox {
    view_box: Option<[f32; 4]>,
    fit: SvgFit,
}

impl SvgViewBox {
    pub fn from_attributes(view_box: Option<&str>, preserve_aspect_ratio: Option<&str>) -> Self {
        let view_box = view_box.and_then(view_box_from_attribute);
        Self {
            view_box,
            fit: fit_from_attribute(view_box.is_some(), preserve_aspect_ratio),
        }
    }

    /// The width and height that percentages inside of the `<svg>` refer to, unless it is those of
    /// its box.
    pub fn size(&self) -> Option<(f32, f32)> {
        self.view_box.map(|[_, _, width, height]| (width, height))
    }

    /// From the units inside of the `<svg>` to those of its box, which has the given size.
    pub fn matrix(&self, width: f32, height: f32) -> [f64; 6] {
        fit_view_box(self.view_box, self.fit, width as f64, height as f64).as_coeffs()
    }
}

/// From the units inside an element of a drawing to those around it, without `x` and `y`. For
/// `transform-box: fill-box`, the element counts as empty, as layout doesn't know its size.
pub fn svg_transform(
    style: &ComputedValues,
    attribute: Option<&str>,
    viewport: (f32, f32),
) -> [f64; 6] {
    let attribute = attribute.map(matrix_of_attribute);
    match css_transform(style, || attribute, || viewport, |_| Default::default()) {
        Some(matrix) => matrix.map(f64::from),
        None => attribute.unwrap_or_default().as_coeffs(),
    }
}

/// The matrix that does what `inner` does and then what `outer` does.
pub fn combine_matrices(outer: [f64; 6], inner: [f64; 6]) -> [f64; 6] {
    (Affine::new(outer) * Affine::new(inner)).as_coeffs()
}
