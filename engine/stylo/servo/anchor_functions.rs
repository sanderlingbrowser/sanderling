/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: replaces `anchor()` and `anchor-size()` in computed values with lengths, once
//! layout knows where the anchors are.
//!
//! <https://drafts.csswg.org/css-anchor-position-1/#anchor-pos>

use crate::Zero;
use crate::logical_geometry::{PhysicalAxis, PhysicalSide};
use crate::properties::ComputedValues;
use crate::properties::style_structs;
use crate::values::DashedIdent;
use crate::values::computed::length_percentage::{
    AllowAnchorPosResolutionInCalcPercentage, CalcAnchorSide, CalcNode, ComputedLeaf, Unpacked,
};
use crate::values::computed::position::AnchorSide;
use crate::values::computed::{Inset, Length, LengthPercentage, Margin, MaxSize, Size};
use crate::values::generics::NonNegative;
use crate::values::generics::length::AnchorSizeKeyword;
use crate::values::generics::position::TreeScoped;

/// Something that knows where anchors are.
pub trait AnchorResolver {
    /// The length that `anchor()` stands for in the inset property of `property_side`.
    fn anchor(
        &self,
        name: &TreeScoped<DashedIdent>,
        side: &AnchorSide,
        property_side: PhysicalSide,
    ) -> Option<Length>;

    /// The length that `anchor-size()` stands for in a property for `property_axis`.
    fn anchor_size(
        &self,
        name: &TreeScoped<DashedIdent>,
        size: AnchorSizeKeyword,
        property_axis: PhysicalAxis,
    ) -> Option<Length>;
}

/// For elements that cannot have anchors.
pub struct NoAnchors;

impl AnchorResolver for NoAnchors {
    fn anchor(
        &self,
        _: &TreeScoped<DashedIdent>,
        _: &AnchorSide,
        _: PhysicalSide,
    ) -> Option<Length> {
        None
    }

    fn anchor_size(
        &self,
        _: &TreeScoped<DashedIdent>,
        _: AnchorSizeKeyword,
        _: PhysicalAxis,
    ) -> Option<Length> {
        None
    }
}

fn axis_of(side: PhysicalSide) -> PhysicalAxis {
    match side {
        PhysicalSide::Top | PhysicalSide::Bottom => PhysicalAxis::Vertical,
        PhysicalSide::Left | PhysicalSide::Right => PhysicalAxis::Horizontal,
    }
}

/// Replaces the functions in a `calc()`. This is `None` if one of them is not valid.
fn resolve_calc(
    calc: &LengthPercentage,
    allowed: AllowAnchorPosResolutionInCalcPercentage,
    resolver: &dyn AnchorResolver,
) -> Option<LengthPercentage> {
    fn replace(
        node: &CalcNode,
        allowed: AllowAnchorPosResolutionInCalcPercentage,
        resolver: &dyn AnchorResolver,
    ) -> Result<Option<CalcNode>, ()> {
        let (length, fallback) = match node {
            CalcNode::Anchor(function) => {
                let AllowAnchorPosResolutionInCalcPercentage::Both(side) = allowed else {
                    return Err(());
                };
                let anchor_side: &CalcAnchorSide = &function.side;
                let length = if function.side.valid_for(side) {
                    resolver.anchor(&function.target_element, &anchor_side.into(), side)
                } else {
                    None
                };
                (length, &function.fallback)
            },
            CalcNode::AnchorSize(function) => {
                let axis = match allowed {
                    AllowAnchorPosResolutionInCalcPercentage::Both(side) => axis_of(side),
                    AllowAnchorPosResolutionInCalcPercentage::AnchorSizeOnly(axis) => axis,
                };
                (
                    resolver.anchor_size(&function.target_element, function.size, axis),
                    &function.fallback,
                )
            },
            _ => return Ok(None),
        };
        if let Some(length) = length {
            return Ok(Some(CalcNode::Leaf(ComputedLeaf::Length(length))));
        }
        let mut node = fallback.as_ref().ok_or(())?.node.clone();
        node.map_node(|node| replace(node, allowed, resolver))?;
        Ok(Some(node))
    }

    let Unpacked::Calc(calc) = calc.unpack() else {
        return Some(calc.clone());
    };
    let (mut node, clamping_mode) = calc.node_and_clamping_mode();
    node.map_node(|node| replace(node, allowed, resolver))
        .ok()?;
    Some(LengthPercentage::new_calc(node, clamping_mode))
}

fn has_anchor_function_in_inset(inset: &Inset) -> bool {
    !matches!(inset, Inset::Auto | Inset::LengthPercentage(_))
}

fn resolve_inset(inset: &Inset, side: PhysicalSide, resolver: &dyn AnchorResolver) -> Inset {
    let length = |length| Inset::LengthPercentage(LengthPercentage::new_length(length));
    let (resolved, fallback) = match inset {
        Inset::Auto | Inset::LengthPercentage(_) => return inset.clone(),
        Inset::AnchorFunction(function) => (
            function
                .side
                .valid_for(side)
                .then(|| resolver.anchor(&function.target_element, &function.side, side))
                .flatten(),
            &function.fallback,
        ),
        Inset::AnchorSizeFunction(function) => (
            resolver.anchor_size(&function.target_element, function.size, axis_of(side)),
            &function.fallback,
        ),
        Inset::AnchorContainingCalcFunction(calc) => {
            let allowed = AllowAnchorPosResolutionInCalcPercentage::Both(side);
            return resolve_calc(calc, allowed, resolver)
                .map_or(Inset::Auto, Inset::LengthPercentage);
        },
    };
    if let Some(resolved) = resolved {
        return length(resolved);
    }
    fallback
        .as_ref()
        .map_or(Inset::Auto, |inset| resolve_inset(inset, side, resolver))
}

fn has_anchor_function_in_margin(margin: &Margin) -> bool {
    !matches!(margin, Margin::Auto | Margin::LengthPercentage(_))
}

fn resolve_margin(margin: &Margin, side: PhysicalSide, resolver: &dyn AnchorResolver) -> Margin {
    let axis = axis_of(side);
    let resolved = match margin {
        Margin::Auto | Margin::LengthPercentage(_) => return margin.clone(),
        Margin::AnchorSizeFunction(function) => {
            match resolver.anchor_size(&function.target_element, function.size, axis) {
                Some(length) => Some(Margin::LengthPercentage(LengthPercentage::new_length(length))),
                None => function
                    .fallback
                    .as_ref()
                    .map(|margin| resolve_margin(margin, side, resolver)),
            }
        },
        Margin::AnchorContainingCalcFunction(calc) => resolve_calc(
            calc,
            AllowAnchorPosResolutionInCalcPercentage::AnchorSizeOnly(axis),
            resolver,
        )
        .map(Margin::LengthPercentage),
    };
    resolved.unwrap_or_else(|| Margin::LengthPercentage(LengthPercentage::zero()))
}

macro_rules! resolve_size {
    ($has_function:ident, $resolve:ident, $type:ident, $initial:expr) => {
        fn $has_function(size: &$type) -> bool {
            matches!(
                size,
                $type::AnchorSizeFunction(_) | $type::AnchorContainingCalcFunction(_)
            )
        }

        fn $resolve(size: &$type, axis: PhysicalAxis, resolver: &dyn AnchorResolver) -> $type {
            let resolved = match size {
                $type::AnchorSizeFunction(function) => {
                    match resolver.anchor_size(&function.target_element, function.size, axis) {
                        Some(length) => Some($type::LengthPercentage(NonNegative(
                            LengthPercentage::new_length(length),
                        ))),
                        None => function
                            .fallback
                            .as_ref()
                            .map(|size| $resolve(size, axis, resolver)),
                    }
                },
                $type::AnchorContainingCalcFunction(calc) => resolve_calc(
                    &calc.0,
                    AllowAnchorPosResolutionInCalcPercentage::AnchorSizeOnly(axis),
                    resolver,
                )
                .map(|size| $type::LengthPercentage(NonNegative(size))),
                _ => return size.clone(),
            };
            resolved.unwrap_or($initial)
        }
    };
}
resolve_size!(has_function_in_size, resolve_size, Size, Size::Auto);
resolve_size!(
    has_function_in_max_size,
    resolve_max_size,
    MaxSize,
    MaxSize::None
);

/// Whether an inset or a size has `anchor()` or `anchor-size()`.
pub fn position_has_anchor_functions(position: &style_structs::Position) -> bool {
    has_anchor_function_in_inset(&position.top)
        || has_anchor_function_in_inset(&position.right)
        || has_anchor_function_in_inset(&position.bottom)
        || has_anchor_function_in_inset(&position.left)
        || has_function_in_size(&position.width)
        || has_function_in_size(&position.height)
        || has_function_in_size(&position.min_width)
        || has_function_in_size(&position.min_height)
        || has_function_in_max_size(&position.max_width)
        || has_function_in_max_size(&position.max_height)
}

/// Whether a margin has `anchor-size()`.
pub fn margin_has_anchor_functions(margin: &style_structs::Margin) -> bool {
    has_anchor_function_in_margin(&margin.margin_top)
        || has_anchor_function_in_margin(&margin.margin_right)
        || has_anchor_function_in_margin(&margin.margin_bottom)
        || has_anchor_function_in_margin(&margin.margin_left)
}

/// Whether a style has `anchor()` or `anchor-size()` anywhere.
pub fn has_anchor_functions(style: &ComputedValues) -> bool {
    position_has_anchor_functions(style.get_position())
        || margin_has_anchor_functions(style.get_margin())
}

/// Replaces all functions in insets and sizes.
pub fn resolve_position(position: &mut style_structs::Position, resolver: &dyn AnchorResolver) {
    use PhysicalAxis::{Horizontal, Vertical};
    position.top = resolve_inset(&position.top, PhysicalSide::Top, resolver);
    position.right = resolve_inset(&position.right, PhysicalSide::Right, resolver);
    position.bottom = resolve_inset(&position.bottom, PhysicalSide::Bottom, resolver);
    position.left = resolve_inset(&position.left, PhysicalSide::Left, resolver);
    position.width = resolve_size(&position.width, Horizontal, resolver);
    position.height = resolve_size(&position.height, Vertical, resolver);
    position.min_width = resolve_size(&position.min_width, Horizontal, resolver);
    position.min_height = resolve_size(&position.min_height, Vertical, resolver);
    position.max_width = resolve_max_size(&position.max_width, Horizontal, resolver);
    position.max_height = resolve_max_size(&position.max_height, Vertical, resolver);
}

/// Replaces all functions in margins.
pub fn resolve_margins(margin: &mut style_structs::Margin, resolver: &dyn AnchorResolver) {
    margin.margin_top = resolve_margin(&margin.margin_top, PhysicalSide::Top, resolver);
    margin.margin_right = resolve_margin(&margin.margin_right, PhysicalSide::Right, resolver);
    margin.margin_bottom = resolve_margin(&margin.margin_bottom, PhysicalSide::Bottom, resolver);
    margin.margin_left = resolve_margin(&margin.margin_left, PhysicalSide::Left, resolver);
}
