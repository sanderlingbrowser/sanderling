/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: `filter: url(#id)` and `backdrop-filter: url(#id)`.
//!
//! The script thread writes the `<filter>` elements that are asked for as text (`inline_svg.rs`
//! there), and the library that draws SVG reads them for the size of a box. What it finds becomes a
//! filter graph of WebRender.

use std::cell::RefCell;
use std::fmt::Write;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use layout_api::SvgFilters;
use resvg::usvg;
use resvg::usvg::filter::{
    ColorInterpolation, ColorMatrixKind, CompositeOperator, Filter, Input, Kind,
    MorphologyOperator, TransferFunction,
};
use rustc_hash::{FxHashMap, FxHasher};
use style::properties::ComputedValues;
use style::values::computed::Filter as ComputedFilter;
use style::values::computed::url::ComputedUrl;
use webrender_api::units::{LayoutPoint, LayoutRect, LayoutSize};
use webrender_api::{
    ColorF, ComponentTransferFuncType, FilterData, FilterOp, FilterOpGraphNode,
    FilterOpGraphPictureBufferId, FilterOpGraphPictureReference, SVGFE_GRAPH_MAX,
};

/// Room around a box for filter functions, which have no region of their own.
const FAR: f32 = 10_000.;

/// What WebRender needs for a list of filters.
#[derive(Clone, Default)]
pub(super) struct FilterGraph {
    pub(super) ops: Vec<FilterOp>,
    pub(super) datas: Vec<FilterData>,
}

/// The id in `url(#id)`, as it is written there. Elements in other files are not supported.
pub(super) fn id_of_url(url: &ComputedUrl) -> Option<&str> {
    let url = url.url()?;
    // `#id` in a stylesheet has the address of that sheet here.
    if url.path().ends_with(".svg") {
        return None;
    }
    url.fragment().filter(|id| !id.is_empty())
}

/// The ids of all elements that a list refers to.
pub(super) fn wanted_ids(filters: &[ComputedFilter]) -> impl Iterator<Item = &str> {
    filters.iter().filter_map(|filter| match filter {
        ComputedFilter::Url(url) => id_of_url(url),
        _ => None,
    })
}

thread_local! {
    /// The graphs of the last boxes, by what they were made from, for boxes at the origin.
    static GRAPHS: RefCell<FxHashMap<u64, Option<Rc<FilterGraph>>>> = Default::default();
}

/// The graph for a list that has an `url()`. Nothing if it cannot be used: then the box is to be
/// painted as if there was no filter.
pub(super) fn graph(
    filters: &[ComputedFilter],
    style: &ComputedValues,
    sources: &SvgFilters,
    border_rect: LayoutRect,
) -> Option<FilterGraph> {
    let size = border_rect.size();
    if size.width <= 0. || size.height <= 0. {
        return None;
    }
    let mut document = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" \
         width=\"{0}\" height=\"{1}\">",
        size.width, size.height,
    );
    for (at, id) in wanted_ids(filters).enumerate() {
        // Without the element the whole list does not count.
        let source = sources.get(id)?;
        if !wanted_ids(filters).take(at).any(|other| other == id) {
            document.push_str(&source.source);
        }
    }
    for filter in filters {
        _ = write!(
            document,
            "<rect width=\"{}\" height=\"{}\" filter=\"",
            size.width, size.height
        );
        write_filter(&mut document, filter, style, sources)?;
        document.push_str("\"/>");
    }
    document.push_str("</svg>");

    let mut hasher = FxHasher::default();
    document.hash(&mut hasher);
    let key = hasher.finish();
    let graph = GRAPHS.with_borrow_mut(|graphs| {
        if graphs.len() > 200 {
            graphs.clear();
        }
        graphs
            .entry(key)
            .or_insert_with(|| {
                let is_function: Vec<_> = filters
                    .iter()
                    .map(|filter| !matches!(filter, ComputedFilter::Url(_)))
                    .collect();
                build(&document, &is_function, size).map(Rc::new)
            })
            .clone()
    })?;

    let mut graph = (*graph).clone();
    let offset = border_rect.min.to_vector();
    for op in &mut graph.ops {
        let node = node_of(op)?;
        node.subregion = node.subregion.translate(offset);
    }
    Some(graph)
}

fn write_filter(
    out: &mut String,
    filter: &ComputedFilter,
    style: &ComputedValues,
    sources: &SvgFilters,
) -> Option<()> {
    match filter {
        ComputedFilter::Blur(radius) => write!(out, "blur({}px)", radius.px()),
        ComputedFilter::Brightness(amount) => write!(out, "brightness({})", amount.0),
        ComputedFilter::Contrast(amount) => write!(out, "contrast({})", amount.0),
        ComputedFilter::Grayscale(amount) => write!(out, "grayscale({})", amount.0),
        ComputedFilter::HueRotate(angle) => write!(out, "hue-rotate({}deg)", angle.degrees()),
        ComputedFilter::Invert(amount) => write!(out, "invert({})", amount.0),
        ComputedFilter::Opacity(amount) => write!(out, "opacity({})", amount.0),
        ComputedFilter::Saturate(amount) => write!(out, "saturate({})", amount.0),
        ComputedFilter::Sepia(amount) => write!(out, "sepia({})", amount.0),
        ComputedFilter::DropShadow(shadow) => {
            let color = super::rgba(style.resolve_color(&shadow.color));
            let byte = |value: f32| (value.clamp(0., 1.) * 255.).round() as u8;
            write!(
                out,
                "drop-shadow(rgba({},{},{},{}) {}px {}px {}px)",
                byte(color.r),
                byte(color.g),
                byte(color.b),
                color.a,
                shadow.horizontal.px(),
                shadow.vertical.px(),
                shadow.blur.px(),
            )
        }
        ComputedFilter::Url(url) => {
            // The id of the element, and not as it is in the address.
            write!(out, "url(#{})", sources.get(id_of_url(url)?)?.id)
        }
    }
    .ok()
}

/// Reads the document, in which each filter of the list has an element of its own.
fn build(document: &str, is_function: &[bool], size: LayoutSize) -> Option<FilterGraph> {
    // Pictures in a filter cannot be drawn. The library would leave them out, and the box with them.
    if document.contains("feImage") {
        return None;
    }
    // It would also open files of this computer.
    let options = usvg::Options {
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(|_, _| None),
        },
        ..Default::default()
    };
    let tree = usvg::Tree::from_str(document, &options).ok()?;
    let groups = tree.root().children();
    // Elements with a filter that is not valid are left out.
    if groups.len() != is_function.len() {
        return None;
    }
    let everywhere = LayoutRect::from_size(size).inflate(FAR, FAR);
    let mut builder = Builder::default();
    let mut source = None;
    for (group, is_function) in groups.iter().zip(is_function) {
        let usvg::Node::Group(group) = group else {
            return None;
        };
        for filter in group.filters() {
            let region = is_function.then_some(everywhere);
            source = Some(builder.filter(filter, source, region)?);
        }
    }
    source?;
    Some(builder.graph)
}

/// The rectangle, without what is too far away to be seen.
fn layout_rect(rect: usvg::NonZeroRect) -> LayoutRect {
    LayoutRect::new(
        LayoutPoint::new(length(rect.left()), length(rect.top())),
        LayoutPoint::new(length(rect.right()), length(rect.bottom())),
    )
}

/// WebRender has the same limit.
fn length(value: f32) -> f32 {
    if value.is_nan() {
        0.
    } else {
        value.clamp(-1_000_000., 1_000_000.)
    }
}

fn reference(id: usize) -> FilterOpGraphPictureReference {
    FilterOpGraphPictureReference {
        buffer_id: FilterOpGraphPictureBufferId::BufferId(id as i16),
    }
}

fn color(color: usvg::Color, opacity: usvg::Opacity) -> ColorF {
    let channel = |value: u8| f32::from(value) / 255.;
    ColorF::new(
        channel(color.red),
        channel(color.green),
        channel(color.blue),
        opacity.get(),
    )
}

#[derive(Default)]
struct Builder {
    graph: FilterGraph,
}

/// The pictures that the parts of one filter can use.
struct Pictures {
    /// What came out of the filter before this one, if it is not the first.
    source: Option<usize>,
    region: LayoutRect,
    graphic: Option<usize>,
    alpha: Option<usize>,
    results: Vec<(String, usize)>,
}

impl Builder {
    /// Adds an operation, and returns the id of the picture it makes.
    fn add(&mut self, op: FilterOp) -> Option<usize> {
        // One more may follow for the opacity of the box.
        if self.graph.ops.len() + 1 >= SVGFE_GRAPH_MAX {
            return None;
        }
        self.graph.ops.push(op);
        Some(self.graph.ops.len() - 1)
    }

    fn input(&mut self, input: &Input, pictures: &mut Pictures) -> Option<usize> {
        let node = |source: Option<usize>| FilterOpGraphNode {
            linear: false,
            input: source.map(reference).unwrap_or_default(),
            input2: Default::default(),
            subregion: pictures.region,
        };
        match input {
            Input::Reference(name) => pictures
                .results
                .iter()
                .rev()
                .find(|(other, _)| other == name)
                .map(|(_, id)| *id),
            Input::SourceGraphic => {
                if pictures.graphic.is_none() {
                    // Everything outside of the region of the filter is cut off.
                    let node = node(pictures.source);
                    pictures.graphic = self.add(match pictures.source {
                        Some(_) => FilterOp::SVGFEIdentity { node },
                        None => FilterOp::SVGFESourceGraphic { node },
                    });
                }
                pictures.graphic
            }
            Input::SourceAlpha => {
                if pictures.alpha.is_none() {
                    let node = node(pictures.source);
                    pictures.alpha = self.add(match pictures.source {
                        Some(_) => FilterOp::SVGFEToAlpha { node },
                        None => FilterOp::SVGFESourceAlpha { node },
                    });
                }
                pictures.alpha
            }
        }
    }

    /// Adds a filter that is applied to the picture `source`, or to the box itself. Returns the id
    /// of what comes out, or nothing if it has parts that WebRender cannot draw.
    fn filter(
        &mut self,
        filter: &Filter,
        source: Option<usize>,
        region: Option<LayoutRect>,
    ) -> Option<usize> {
        let mut pictures = Pictures {
            source,
            region: region.unwrap_or_else(|| layout_rect(filter.rect())),
            graphic: None,
            alpha: None,
            results: Vec::new(),
        };
        if source.is_none() {
            // The graph has to start with this.
            self.input(&Input::SourceGraphic, &mut pictures)?;
        }
        let mut last = None;
        for primitive in filter.primitives() {
            let subregion = region.unwrap_or_else(|| {
                layout_rect(primitive.rect())
                    .intersection(&pictures.region)
                    .unwrap_or_default()
            });
            let linear = primitive.color_interpolation() == ColorInterpolation::LinearRGB;
            let id = self.primitive(primitive.kind(), linear, subregion, &mut pictures)?;
            pictures.results.push((primitive.result().to_owned(), id));
            last = Some(id);
        }
        last
    }

    fn primitive(
        &mut self,
        kind: &Kind,
        linear: bool,
        subregion: LayoutRect,
        pictures: &mut Pictures,
    ) -> Option<usize> {
        let node = |input: usize| FilterOpGraphNode {
            linear,
            input: reference(input),
            input2: Default::default(),
            subregion,
        };
        let node2 = |input: usize, input2: usize| FilterOpGraphNode {
            input2: reference(input2),
            ..node(input)
        };
        let flood = |color: ColorF| FilterOp::SVGFEFlood {
            node: FilterOpGraphNode {
                linear: false,
                input: Default::default(),
                input2: Default::default(),
                subregion,
            },
            color,
        };
        let op = match kind {
            Kind::Blend(blend) => {
                let node = node2(
                    self.input(blend.input1(), pictures)?,
                    self.input(blend.input2(), pictures)?,
                );
                match blend.mode() {
                    usvg::BlendMode::Normal => FilterOp::SVGFEBlendNormal { node },
                    usvg::BlendMode::Multiply => FilterOp::SVGFEBlendMultiply { node },
                    usvg::BlendMode::Screen => FilterOp::SVGFEBlendScreen { node },
                    usvg::BlendMode::Overlay => FilterOp::SVGFEBlendOverlay { node },
                    usvg::BlendMode::Darken => FilterOp::SVGFEBlendDarken { node },
                    usvg::BlendMode::Lighten => FilterOp::SVGFEBlendLighten { node },
                    usvg::BlendMode::ColorDodge => FilterOp::SVGFEBlendColorDodge { node },
                    usvg::BlendMode::ColorBurn => FilterOp::SVGFEBlendColorBurn { node },
                    usvg::BlendMode::HardLight => FilterOp::SVGFEBlendHardLight { node },
                    usvg::BlendMode::SoftLight => FilterOp::SVGFEBlendSoftLight { node },
                    usvg::BlendMode::Difference => FilterOp::SVGFEBlendDifference { node },
                    usvg::BlendMode::Exclusion => FilterOp::SVGFEBlendExclusion { node },
                    usvg::BlendMode::Hue => FilterOp::SVGFEBlendHue { node },
                    usvg::BlendMode::Saturation => FilterOp::SVGFEBlendSaturation { node },
                    usvg::BlendMode::Color => FilterOp::SVGFEBlendColor { node },
                    usvg::BlendMode::PlusLighter => FilterOp::SVGFECompositeLighter { node },
                    usvg::BlendMode::Luminosity => FilterOp::SVGFEBlendLuminosity { node },
                }
            }
            Kind::ColorMatrix(matrix) => FilterOp::SVGFEColorMatrix {
                node: node(self.input(matrix.input(), pictures)?),
                values: color_matrix(matrix.kind())?,
            },
            Kind::ComponentTransfer(transfer) => {
                let input = self.input(transfer.input(), pictures)?;
                self.graph.datas.push(transfer_data([
                    transfer.func_r(),
                    transfer.func_g(),
                    transfer.func_b(),
                    transfer.func_a(),
                ]));
                FilterOp::SVGFEComponentTransfer { node: node(input) }
            }
            Kind::Composite(composite) => {
                let node = node2(
                    self.input(composite.input1(), pictures)?,
                    self.input(composite.input2(), pictures)?,
                );
                match composite.operator() {
                    CompositeOperator::Over => FilterOp::SVGFECompositeOver { node },
                    CompositeOperator::In => FilterOp::SVGFECompositeIn { node },
                    CompositeOperator::Out => FilterOp::SVGFECompositeOut { node },
                    CompositeOperator::Atop => FilterOp::SVGFECompositeATop { node },
                    CompositeOperator::Xor => FilterOp::SVGFECompositeXOR { node },
                    CompositeOperator::Lighter => FilterOp::SVGFECompositeLighter { node },
                    CompositeOperator::Arithmetic { k1, k2, k3, k4 } => {
                        FilterOp::SVGFECompositeArithmetic {
                            node,
                            k1,
                            k2,
                            k3,
                            k4,
                        }
                    }
                }
            }
            Kind::DropShadow(shadow) => FilterOp::SVGFEDropShadow {
                node: node(self.input(shadow.input(), pictures)?),
                color: color(shadow.color(), shadow.opacity()),
                dx: length(shadow.dx()),
                dy: length(shadow.dy()),
                std_deviation_x: length(shadow.std_dev_x().get()),
                std_deviation_y: length(shadow.std_dev_y().get()),
            },
            Kind::Flood(one) => flood(color(one.color(), one.opacity())),
            Kind::GaussianBlur(blur) => FilterOp::SVGFEGaussianBlur {
                node: node(self.input(blur.input(), pictures)?),
                std_deviation_x: length(blur.std_dev_x().get()),
                std_deviation_y: length(blur.std_dev_y().get()),
            },
            Kind::Merge(merge) => {
                // One on top of the other, the first at the bottom.
                let mut inputs = merge.inputs().iter();
                let Some(first) = inputs.next() else {
                    return self.add(flood(ColorF::TRANSPARENT));
                };
                let mut below = self.input(first, pictures)?;
                if merge.inputs().len() == 1 {
                    return self.add(FilterOp::SVGFEIdentity { node: node(below) });
                }
                for input in inputs {
                    let above = self.input(input, pictures)?;
                    below = self.add(FilterOp::SVGFECompositeOver {
                        node: node2(above, below),
                    })?;
                }
                return Some(below);
            }
            Kind::Morphology(morphology) => {
                let input = self.input(morphology.input(), pictures)?;
                let radius_x = length(morphology.radius_x().get()).max(0.);
                let radius_y = length(morphology.radius_y().get()).max(0.);
                let step = |node, radius_x, radius_y| match morphology.operator() {
                    _ if radius_x <= 0. && radius_y <= 0. => FilterOp::SVGFEIdentity { node },
                    MorphologyOperator::Erode => FilterOp::SVGFEMorphologyErode {
                        node,
                        radius_x,
                        radius_y,
                    },
                    MorphologyOperator::Dilate => FilterOp::SVGFEMorphologyDilate {
                        node,
                        radius_x,
                        radius_y,
                    },
                };
                if radius_x <= 0. || radius_y <= 0. {
                    return self.add(step(node(input), radius_x, radius_y));
                }
                // Each pixel looks at all in its rectangle. A row, and then a column of the results,
                // gives the same with far fewer. The rows above and below the region count too; the
                // shader looks no further than 16 pixels.
                let rows = self.add(step(
                    FilterOpGraphNode {
                        subregion: subregion.inflate(0., radius_y.min(200.)),
                        ..node(input)
                    },
                    radius_x,
                    0.,
                ))?;
                step(node(rows), 0., radius_y)
            }
            Kind::Offset(offset) => FilterOp::SVGFEOffset {
                node: node(self.input(offset.input(), pictures)?),
                offset_x: length(offset.dx()),
                offset_y: length(offset.dy()),
            },
            // WebRender has names for these, but does not draw them. Without the displacement, a
            // box is there as it is, and noise by itself is hardly to be seen.
            Kind::DisplacementMap(map) => FilterOp::SVGFEIdentity {
                node: node(self.input(map.input1(), pictures)?),
            },
            Kind::Turbulence(_) => flood(ColorF::TRANSPARENT),
            Kind::ConvolveMatrix(_)
            | Kind::DiffuseLighting(_)
            | Kind::SpecularLighting(_)
            | Kind::Image(_)
            | Kind::Tile(_) => return None,
        };
        self.add(op)
    }
}

/// <https://drafts.fxtf.org/filter-effects/#feColorMatrixElement>
fn color_matrix(kind: &ColorMatrixKind) -> Option<[f32; 20]> {
    // Row by row, as in the specification.
    let rows: [f32; 20] = match kind {
        ColorMatrixKind::Matrix(values) => values.as_slice().try_into().ok()?,
        ColorMatrixKind::Saturate(amount) => {
            let s = amount.get();
            [
                0.213 + 0.787 * s,
                0.715 - 0.715 * s,
                0.072 - 0.072 * s,
                0.,
                0.,
                0.213 - 0.213 * s,
                0.715 + 0.285 * s,
                0.072 - 0.072 * s,
                0.,
                0.,
                0.213 - 0.213 * s,
                0.715 - 0.715 * s,
                0.072 + 0.928 * s,
                0.,
                0.,
                0.,
                0.,
                0.,
                1.,
                0.,
            ]
        }
        ColorMatrixKind::HueRotate(angle) => {
            let (sin, cos) = angle.to_radians().sin_cos();
            [
                0.213 + cos * 0.787 - sin * 0.213,
                0.715 - cos * 0.715 - sin * 0.715,
                0.072 - cos * 0.072 + sin * 0.928,
                0.,
                0.,
                0.213 - cos * 0.213 + sin * 0.143,
                0.715 + cos * 0.285 + sin * 0.140,
                0.072 - cos * 0.072 - sin * 0.283,
                0.,
                0.,
                0.213 - cos * 0.213 - sin * 0.787,
                0.715 - cos * 0.715 + sin * 0.715,
                0.072 + cos * 0.928 + sin * 0.072,
                0.,
                0.,
                0.,
                0.,
                0.,
                1.,
                0.,
            ]
        }
        ColorMatrixKind::LuminanceToAlpha => [
            0., 0., 0., 0., 0., 0., 0., 0., 0., 0., 0., 0., 0., 0., 0., 0.2125, 0.7154, 0.0721, 0.,
            0.,
        ],
    };
    // WebRender wants the columns.
    Some(std::array::from_fn(|i| rows[i % 4 * 5 + i / 4]))
}

/// The results of the four functions for all 256 values. Their channels are interleaved, as the
/// shader wants them.
fn transfer_data(functions: [&TransferFunction; 4]) -> FilterData {
    let values: Vec<f32> = (0..256 * 4)
        .map(|i| transfer(functions[i % 4], (i / 4) as f32 / 255.))
        .collect();
    let part = |at: usize| values[at * 256..(at + 1) * 256].to_vec();
    FilterData {
        func_r_type: ComponentTransferFuncType::Table,
        r_values: part(0),
        func_g_type: ComponentTransferFuncType::Table,
        g_values: part(1),
        func_b_type: ComponentTransferFuncType::Table,
        b_values: part(2),
        func_a_type: ComponentTransferFuncType::Table,
        a_values: part(3),
    }
}

fn transfer(function: &TransferFunction, value: f32) -> f32 {
    match function {
        TransferFunction::Identity => value,
        TransferFunction::Table(table) => match table.len() {
            0 => value,
            1 => table[0],
            len => {
                let at = value * (len - 1) as f32;
                let first = (at as usize).min(len - 2);
                table[first] + (at - first as f32) * (table[first + 1] - table[first])
            }
        },
        TransferFunction::Discrete(table) if table.is_empty() => value,
        TransferFunction::Discrete(table) => {
            table[((value * table.len() as f32) as usize).min(table.len() - 1)]
        }
        TransferFunction::Linear { slope, intercept } => slope * value + intercept,
        TransferFunction::Gamma {
            amplitude,
            exponent,
            offset,
        } => amplitude * value.powf(*exponent) + offset,
    }
    .clamp(0., 1.)
}

/// The part of an operation that all of them have.
fn node_of(op: &mut FilterOp) -> Option<&mut FilterOpGraphNode> {
    match op {
        FilterOp::SVGFESourceGraphic { node, .. }
        | FilterOp::SVGFESourceAlpha { node, .. }
        | FilterOp::SVGFEIdentity { node, .. }
        | FilterOp::SVGFEToAlpha { node, .. }
        | FilterOp::SVGFEFlood { node, .. }
        | FilterOp::SVGFEBlendDarken { node, .. }
        | FilterOp::SVGFEBlendLighten { node, .. }
        | FilterOp::SVGFEBlendMultiply { node, .. }
        | FilterOp::SVGFEBlendNormal { node, .. }
        | FilterOp::SVGFEBlendScreen { node, .. }
        | FilterOp::SVGFEBlendOverlay { node, .. }
        | FilterOp::SVGFEBlendColorDodge { node, .. }
        | FilterOp::SVGFEBlendColorBurn { node, .. }
        | FilterOp::SVGFEBlendHardLight { node, .. }
        | FilterOp::SVGFEBlendSoftLight { node, .. }
        | FilterOp::SVGFEBlendDifference { node, .. }
        | FilterOp::SVGFEBlendExclusion { node, .. }
        | FilterOp::SVGFEBlendHue { node, .. }
        | FilterOp::SVGFEBlendSaturation { node, .. }
        | FilterOp::SVGFEBlendColor { node, .. }
        | FilterOp::SVGFEBlendLuminosity { node, .. }
        | FilterOp::SVGFEColorMatrix { node, .. }
        | FilterOp::SVGFEComponentTransfer { node, .. }
        | FilterOp::SVGFECompositeArithmetic { node, .. }
        | FilterOp::SVGFECompositeATop { node, .. }
        | FilterOp::SVGFECompositeIn { node, .. }
        | FilterOp::SVGFECompositeLighter { node, .. }
        | FilterOp::SVGFECompositeOut { node, .. }
        | FilterOp::SVGFECompositeOver { node, .. }
        | FilterOp::SVGFECompositeXOR { node, .. }
        | FilterOp::SVGFEDropShadow { node, .. }
        | FilterOp::SVGFEGaussianBlur { node, .. }
        | FilterOp::SVGFEMorphologyDilate { node, .. }
        | FilterOp::SVGFEMorphologyErode { node, .. }
        | FilterOp::SVGFEOffset { node, .. } => Some(node),
        _ => None,
    }
}
