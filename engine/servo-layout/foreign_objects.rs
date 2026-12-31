/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: HTML inside an inline `<svg>`, in `<foreignObject>`. Diagrams often have their labels
//! there, those of Mermaid for example.
//!
//! An `<svg>` is one image for layout. Each `<foreignObject>` in it gets a box over that image, with
//! a transform that puts it where it belongs in the drawing. So everything in the drawing is below
//! it, also what comes later in the document, and clips, masks and filters of the elements around it
//! do not count.

use app_units::Au;
use layout_api::{LayoutElement, LayoutNode};
use malloc_size_of_derive::MallocSizeOf;
use script::layout_dom::{ServoLayoutNode, SvgViewBox, combine_matrices, svg_transform};
use servo_arc::Arc as ServoArc;
use style::Zero;
use style::dom::NodeInfo;
use style::properties::ComputedValues;
use style::values::computed::{
    Length, LengthPercentage, Size, TransformOperation, TransformOrigin,
};
use style::values::generics::transform::{
    GenericMatrix, GenericRotate, GenericScale, GenericTransform, GenericTranslate,
};
use web_atoms::{LocalName, ns};

use crate::container_queries::children_await_layout;
use crate::containing_block::{ContainingBlock, ContainingBlockSize};
use crate::context::LayoutContext;
use crate::dom::{LayoutBox, NodeExt, WeakLayoutBox};
use crate::dom_traversal::{Contents, NodeAndStyleInfo, NonReplacedContents};
use crate::formatting_contexts::IndependentFormattingContext;
use crate::fragment_tree::{BoxFragment, Fragment, FragmentAndLogicalRect, PhysicalBoxSides};
use crate::geom::{LogicalRect, LogicalVec2, PhysicalPoint, PhysicalRect, PhysicalSize};
use crate::positioned::PositioningContext;
use crate::sizing::{LazySize, SizeConstraint};
use crate::style_ext::{Display, DisplayInside};
use crate::{ArcRefCell, PropagatedBoxTreeData};

/// Elements below this are left out, so that a page cannot use up the stack.
const MAX_DEPTH: usize = 200;

const IDENTITY: [f64; 6] = [1., 0., 0., 1., 0., 0.];

#[derive(Debug, MallocSizeOf)]
pub(crate) struct ForeignObjects {
    #[ignore_malloc_size_of = "Has nothing on the heap"]
    view_box: SvgViewBox,
    objects: Vec<ForeignObject>,
}

#[derive(Debug, MallocSizeOf)]
struct ForeignObject {
    context: ArcRefCell<IndependentFormattingContext>,
    place: Place,
}

/// What the elements around something in a drawing do to it.
#[derive(Clone, Copy, Debug, MallocSizeOf)]
struct Place {
    /// From the units here to those of the outermost `<svg>`.
    matrix: [f64; 6],
    /// What percentages refer to, if it is not the box of the outermost `<svg>`.
    viewport: Option<(f32, f32)>,
    opacity: f32,
}

fn attribute(node: &ServoLayoutNode<'_>, name: &str) -> Option<String> {
    let element = node.as_element()?;
    let value = element.attribute_as_str(&ns!(), &LocalName::from(name))?;
    Some(value.to_owned())
}

fn view_box(node: &ServoLayoutNode<'_>) -> SvgViewBox {
    SvgViewBox::from_attributes(
        attribute(node, "viewBox").as_deref(),
        attribute(node, "preserveAspectRatio").as_deref(),
    )
}

/// The value of an attribute such as `x` or `width` of an inner `<svg>`.
fn length(node: &ServoLayoutNode<'_>, name: &str, viewport: f32) -> Option<f32> {
    let value = attribute(node, name)?;
    let value = value.trim();
    let number = match value.strip_suffix('%') {
        Some(percentage) => percentage.trim().parse::<f32>().ok()? / 100. * viewport,
        None => value.trim_end_matches("px").parse::<f32>().ok()?,
    };
    number.is_finite().then_some(number)
}

impl ForeignObjects {
    /// The ones in `svg`, which is an outermost `<svg>`.
    pub(crate) fn construct(
        context: &LayoutContext,
        svg: ServoLayoutNode<'_>,
        propagated_data: PropagatedBoxTreeData,
    ) -> Option<Box<Self>> {
        let view_box = view_box(&svg);
        let place = Place {
            matrix: IDENTITY,
            viewport: view_box.size(),
            opacity: 1.,
        };
        let mut objects = Vec::new();
        collect(context, svg, place, propagated_data, 0, &mut objects);
        (!objects.is_empty()).then(|| Box::new(Self { view_box, objects }))
    }

    pub(crate) fn subtree_size(&self) -> usize {
        self.objects
            .iter()
            .map(|object| object.context.borrow().subtree_size())
            .sum()
    }

    pub(crate) fn attached_to_tree(&self, layout_box: WeakLayoutBox) {
        for object in &self.objects {
            object
                .context
                .borrow_mut()
                .base
                .parent_box
                .replace(layout_box.clone());
        }
    }

    /// `size` is that of the box of the `<svg>`.
    pub(crate) fn layout(
        &self,
        layout_context: &LayoutContext,
        svg_style: &ComputedValues,
        size: PhysicalSize<Au>,
    ) -> Vec<FragmentAndLogicalRect> {
        let (width, height) = (size.width.to_f32_px(), size.height.to_f32_px());
        let outer = self.view_box.matrix(width, height);
        self.objects
            .iter()
            .map(|object| {
                let fragment = object.layout(layout_context, outer, (width, height));
                let rect = LogicalRect::from_physical(
                    fragment.content_rect(),
                    svg_style.writing_mode,
                    LogicalVec2::from_physical_size(&size, svg_style.writing_mode),
                );
                let fragment = Fragment::Box(fragment.into_arc());
                let context = object.context.borrow();
                context.base.set_fragment(fragment.clone());
                FragmentAndLogicalRect::new(fragment, rect)
            })
            .collect()
    }
}

fn collect(
    context: &LayoutContext,
    parent: ServoLayoutNode<'_>,
    place: Place,
    propagated_data: PropagatedBoxTreeData,
    depth: usize,
    objects: &mut Vec<ForeignObject>,
) {
    // The elements in a container have no styles before its first layout, see `container_queries`.
    if depth > MAX_DEPTH || children_await_layout(parent) {
        return;
    }
    let is_switch = parent
        .as_element()
        .is_some_and(|element| &**element.local_name() == "switch");
    for child in parent.flat_tree_children() {
        // An HTML element has nothing to look for here.
        if !child.is_element() || child.as_html_element().is_some() {
            continue;
        }
        let Some(element) = child.as_element() else {
            continue;
        };
        let name = &**element.local_name();
        if matches!(name, "foreignObject" | "g" | "a" | "svg" | "switch") {
            let style = child.style(&context.style_context);
            if !matches!(
                Display::from(style.get_box().display),
                Display::GeneratingBox(..) | Display::Contents
            ) {
                continue;
            }
            let mut place = Place {
                opacity: place.opacity * style.get_effects().opacity,
                ..place
            };
            let viewport = place.viewport.unwrap_or_default();
            if name == "svg" {
                let view_box = view_box(&child);
                let width = length(&child, "width", viewport.0).unwrap_or(viewport.0);
                let height = length(&child, "height", viewport.1).unwrap_or(viewport.1);
                let x = length(&child, "x", viewport.0).unwrap_or(0.);
                let y = length(&child, "y", viewport.1).unwrap_or(0.);
                let start = [1., 0., 0., 1., x as f64, y as f64];
                let matrix = combine_matrices(start, view_box.matrix(width, height));
                place.matrix = combine_matrices(place.matrix, matrix);
                place.viewport = view_box.size().or(Some((width, height)));
            } else {
                let transform = attribute(&child, "transform");
                let matrix = svg_transform(&style, transform.as_deref(), viewport);
                place.matrix = combine_matrices(place.matrix, matrix);
            }
            if name == "foreignObject" {
                objects.push(ForeignObject::new(
                    context,
                    &NodeAndStyleInfo::new(child, style),
                    place,
                    propagated_data,
                ));
            } else {
                collect(context, child, place, propagated_data, depth + 1, objects);
            }
        }
        // A `<switch>` shows only its first child that can be shown.
        if is_switch {
            break;
        }
    }
}

impl ForeignObject {
    fn new(
        context: &LayoutContext,
        info: &NodeAndStyleInfo<'_>,
        place: Place,
        propagated_data: PropagatedBoxTreeData,
    ) -> Self {
        // The matrix is known after the layout. Until then, the style says that there is one, as
        // questions about places on the page go by the style of the box.
        let info = &NodeAndStyleInfo::new(info.node, place_style(&info.style, IDENTITY, 1.));
        let formatting_context = ArcRefCell::new(IndependentFormattingContext::construct(
            context,
            info,
            DisplayInside::FlowRoot {
                is_list_item: false,
            },
            Contents::NonReplaced(NonReplacedContents::OfElement),
            propagated_data,
        ));
        info.node
            .box_slot()
            .set(LayoutBox::Widget(formatting_context.clone()));
        Self {
            context: formatting_context,
            place,
        }
    }

    fn layout(
        &self,
        layout_context: &LayoutContext,
        outer: [f64; 6],
        svg_size: (f32, f32),
    ) -> BoxFragment {
        let context = self.context.borrow();
        let (viewport_width, viewport_height) = self.place.viewport.unwrap_or(svg_size);
        let (viewport_width, viewport_height) = (
            Au::from_f32_px(viewport_width),
            Au::from_f32_px(viewport_height),
        );

        let style = context.style();
        let length = |size: &Size, viewport| match size {
            Size::LengthPercentage(length) => length.to_used_value(viewport).max(Au::zero()),
            _ => Au::zero(),
        };
        let position = style.get_position();
        let size = PhysicalSize::new(
            length(&position.width, viewport_width),
            length(&position.height, viewport_height),
        );
        let start = [
            1.,
            0.,
            0.,
            1.,
            style.get_svg().x.to_used_value(viewport_width).to_f64_px(),
            style.get_svg().y.to_used_value(viewport_height).to_f64_px(),
        ];
        let matrix = combine_matrices(combine_matrices(outer, self.place.matrix), start);
        let style = place_style(style, matrix, self.place.opacity);

        let containing_block = ContainingBlock {
            size: ContainingBlockSize::new(size.width, SizeConstraint::Definite(size.height)),
            style: &style,
        };
        let mut positioning_context = PositioningContext::default();
        let layout = context.layout(
            layout_context,
            &mut positioning_context,
            &containing_block,
            &containing_block,
            None,
            &LazySize::intrinsic(),
        );
        let mut fragment = BoxFragment::new(
            context.base_fragment_info(),
            style.clone(),
            layout.fragments,
            PhysicalRect::new(PhysicalPoint::origin(), size),
            PhysicalBoxSides::zero(),
            layout.specific_layout_info,
        );
        positioning_context.layout_collected_children(layout_context, &mut fragment);
        fragment
    }
}

/// The style of a `<foreignObject>` with the transform and the opacity that it has in the page.
fn place_style(
    style: &ServoArc<ComputedValues>,
    matrix: [f64; 6],
    opacity: f32,
) -> ServoArc<ComputedValues> {
    let mut placed = style.clone_with_flags(style.flags, None);
    let values = ServoArc::get_mut(&mut placed).expect("Nothing else has the copy yet");
    let [a, b, c, d, e, f] = matrix.map(|number| number as f32);
    let style_box = values.mutate_box();
    let matrix = TransformOperation::Matrix(GenericMatrix { a, b, c, d, e, f });
    style_box.transform = GenericTransform(vec![matrix].into());
    style_box.translate = GenericTranslate::None;
    style_box.rotate = GenericRotate::None;
    style_box.scale = GenericScale::None;
    style_box.transform_origin = TransformOrigin::new(
        LengthPercentage::zero(),
        LengthPercentage::zero(),
        Length::zero(),
    );
    values.mutate_effects().opacity = opacity;
    placed
}
