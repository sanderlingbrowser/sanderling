/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! The restyle damage is a hint that tells layout which kind of operations may
//! be needed in presence of incremental style changes.

use bitflags::Flags;

use crate::computed_values::isolation::T as Isolation;
use crate::computed_values::mix_blend_mode::T as MixBlendMode;
use crate::computed_values::transform_style::T as TransformStyle;
use crate::dom::TElement;
use crate::matching::{StyleChange, StyleDifference};
use crate::properties::{
    ComputedValues, all_inherited_style_structs_equal, restyle_damage_rebuild_box,
    restyle_damage_rebuild_stacking_context, restyle_damage_recalculate_overflow,
    restyle_damage_repaint, style_structs,
};
use crate::values::computed::{Contain, ContainerType, ContentVisibility, Image, Perspective};
use crate::values::specified::box_::{DisplayInside, Overflow};
use crate::values::computed::basic_shape::ClipPath;
use crate::values::generics::transform::{GenericRotate, GenericScale, GenericTranslate};
use std::fmt;

bitflags! {
    /// Major phases of layout that need to be run due to the damage to a node during restyling. In
    /// addition to the 4 bytes used for that, the rest of the `u16` is exposed as an extension point
    /// for users of the crate to add their own custom types of damage that correspond to the
    /// layout system they are implementing.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct ServoRestyleDamage: u16 {
        /// Repaint the node itself.
        ///
        /// Propagates both up and down the flow tree.
        const REPAINT = 0b0001;

        /// Rebuilds the stacking contexts.
        ///
        /// Propagates both up and down the flow tree.
        const REBUILD_STACKING_CONTEXT = 0b0011;

        /// Recalculates the scrollable overflow.
        ///
        /// Propagates both up and down the flow tree.
        const RECALCULATE_OVERFLOW = 0b0111;

        /// Any other type of damage, which requires running layout again.
        ///
        /// Propagates both up and down the flow tree.
        const RELAYOUT = 0b1111;
    }
}

malloc_size_of::malloc_size_of_is_0!(ServoRestyleDamage);

impl ServoRestyleDamage {
    /// Compute the `StyleDifference` (including the appropriate restyle damage)
    /// for a given style change between `old` and `new`.
    pub fn compute_style_difference<E: TElement>(
        old: &ComputedValues,
        new: &ComputedValues,
    ) -> StyleDifference {
        if std::ptr::eq(old, new) {
            return StyleDifference {
                damage: ServoRestyleDamage::empty(),
                change: StyleChange::Unchanged,
            };
        }

        let mut damage = compute_damage(old, new);
        if damage.contains(ServoRestyleDamage::RELAYOUT) {
            damage |= E::compute_layout_damage(old, new);
        }

        let mut any_style_changed = !damage.is_empty();
        let mut reset_only = all_inherited_style_structs_equal(old, new);

        // Sanderling: links that were visited have other colors.
        let visited_change = match (old.shown_visited_style(), new.shown_visited_style()) {
            (None, None) => None,
            (Some(old), Some(new)) => {
                let looks_same = old.get_inherited_text() == new.get_inherited_text()
                    && old.get_text() == new.get_text()
                    && old.get_background() == new.get_background()
                    && old.get_border() == new.get_border()
                    && old.get_outline() == new.get_outline();
                (!looks_same).then_some(())
            },
            _ => Some(()),
        };
        if visited_change.is_some() {
            damage.insert(ServoRestyleDamage::REPAINT);
            any_style_changed = true;
            reset_only = false;
        }

        let old_custom_props = old.custom_properties();
        let new_custom_props = new.custom_properties();
        let mut custom_properties_changed = false;
        if old_custom_props.inherited != new_custom_props.inherited {
            any_style_changed = true;
            custom_properties_changed = true;
            reset_only = false;
        } else if old_custom_props.non_inherited != new_custom_props.non_inherited {
            any_style_changed = true;
            custom_properties_changed = true;
        };
        if custom_properties_changed {
            // Paint worklets may depend on custom properties, so if they have changed we should repaint.
            damage.insert(ServoRestyleDamage::REPAINT);
        }

        let change = if any_style_changed {
            StyleChange::Changed {
                reset_only,
                custom_properties_changed,
            }
        } else {
            StyleChange::Unchanged
        };

        // Sanderling: the rules for its scroll bars may have changed, as with
        // `.list:hover::-webkit-scrollbar-thumb`. Only layout asks for their styles, when it paints.
        let scrolls = |overflow| matches!(overflow, Overflow::Scroll | Overflow::Auto);
        if scrolls(new.get_box().overflow_x) || scrolls(new.get_box().overflow_y) {
            damage.insert(ServoRestyleDamage::REPAINT);
        }

        StyleDifference { damage, change }
    }

    /// Returns a bitmask indicating that the frame needs to be reconstructed.
    pub fn reconstruct() -> ServoRestyleDamage {
        // There's no way of knowing what kind of damage system the embedder will use, but part of
        // this interface is that a fully saturated restyle damage means to rebuild everything.
        ServoRestyleDamage::from_bits_retain(<ServoRestyleDamage as Flags>::Bits::MAX)
    }
}

impl Default for ServoRestyleDamage {
    fn default() -> Self {
        Self::empty()
    }
}

impl fmt::Display for ServoRestyleDamage {
    fn fmt(&self, f: &mut fmt::Formatter) -> Result<(), fmt::Error> {
        let mut first_elem = true;

        let to_iter = [
            (ServoRestyleDamage::REPAINT, "Repaint"),
            (
                ServoRestyleDamage::REBUILD_STACKING_CONTEXT,
                "Rebuild stacking context",
            ),
            (
                ServoRestyleDamage::RECALCULATE_OVERFLOW,
                "Recalculate overflow",
            ),
            (ServoRestyleDamage::RELAYOUT, "Relayout"),
        ];

        for &(damage, damage_str) in &to_iter {
            if self.contains(damage) {
                if !first_elem {
                    write!(f, " | ")?;
                }
                write!(f, "{}", damage_str)?;
                first_elem = false;
            }
        }

        if first_elem {
            write!(f, "NoDamage")?;
        }

        Ok(())
    }
}

fn augmented_restyle_damage_rebuild_box(old: &ComputedValues, new: &ComputedValues) -> bool {
    let old_box = old.get_box();
    let new_box = new.get_box();
    restyle_damage_rebuild_box(old, new)
        || old_box.original_display != new_box.original_display
        || old_box.has_transform_or_perspective() != new_box.has_transform_or_perspective()
        || old.get_effects().filter.0.is_empty() != new.get_effects().filter.0.is_empty()
}

/// Sanderling: the ids of `<filter>` elements are collected along with the stacking contexts.
fn asks_for_other_filters(old: &ComputedValues, new: &ComputedValues) -> bool {
    use crate::values::computed::Filter;
    let (old, new) = (old.get_effects(), new.get_effects());
    let has_url = |filters: &[Filter]| filters.iter().any(|f| matches!(f, Filter::Url(_)));
    (has_url(&new.filter.0) && old.filter != new.filter)
        || (has_url(&new.backdrop_filter.0) && old.backdrop_filter != new.backdrop_filter)
}

fn augmented_restyle_damage_rebuild_stacking_context(
    old: &ComputedValues,
    new: &ComputedValues,
) -> bool {
    restyle_damage_rebuild_stacking_context(old, new)
        || old.guarantees_stacking_context() != new.guarantees_stacking_context()
        || asks_for_other_filters(old, new)
}

fn compute_damage(old: &ComputedValues, new: &ComputedValues) -> ServoRestyleDamage {
    // Damage flags higher up the if-else chain imply damage flags lower down the if-else chain,
    // so we can skip the diffing process for later flags if an earlier flag is true
    if augmented_restyle_damage_rebuild_box(old, new) {
        ServoRestyleDamage::RELAYOUT
    } else if restyle_damage_recalculate_overflow(old, new) {
        ServoRestyleDamage::RECALCULATE_OVERFLOW
    } else if augmented_restyle_damage_rebuild_stacking_context(old, new) {
        ServoRestyleDamage::REBUILD_STACKING_CONTEXT
    } else if restyle_damage_repaint(old, new) {
        ServoRestyleDamage::REPAINT
    } else {
        ServoRestyleDamage::empty()
    }
}

impl ComputedValues {
    /// Some properties establish a stacking context when they are set to a non-initial value.
    /// In that case, the damage is only set to `ServoRestyleDamage::REPAINT` because we don't
    /// need to rebuild stacking contexts when the style changes between different non-initial
    /// values. This function checks whether any of these properties is set to a value that
    /// guarantees a stacking context, so that we only do the work when this changes.
    /// Note that it's still possible to establish a stacking context when this returns false.
    pub fn guarantees_stacking_context(&self) -> bool {
        self.get_effects().opacity != 1.0
            || self.get_effects().mix_blend_mode != MixBlendMode::Normal
            || self.get_svg().clip_path != ClipPath::None
            || self.has_mask()
            || self.get_box().isolation == Isolation::Isolate
    }
}

impl ComputedValues {
    /// Sanderling: in which way the size of the box is contained, for container queries. This is
    /// empty for boxes that size containment does not apply to, whatever `container-type` is.
    pub fn used_container_type(&self) -> ContainerType {
        let box_style = self.get_box();
        let display = box_style.display;
        if !box_style.container_type.is_size_container_type()
            || display.is_none()
            || display.is_contents()
            || display.is_inline_flow()
            || !matches!(
                display.inside(),
                DisplayInside::Flow | DisplayInside::FlowRoot | DisplayInside::Flex | DisplayInside::Grid
            )
        {
            return ContainerType::NORMAL;
        }
        box_style.container_type & (ContainerType::SIZE | ContainerType::INLINE_SIZE)
    }

    /// Sanderling: `content-visibility`, as far as it applies to this box.
    pub fn used_content_visibility(&self) -> ContentVisibility {
        let box_style = self.get_box();
        if box_style.content_visibility == ContentVisibility::Visible
            || !self.can_contain_size()
        {
            return ContentVisibility::Visible;
        }
        box_style.content_visibility
    }

    /// Whether size containment applies to this box. Nobody knows here which inline boxes are
    /// replaced ones.
    fn can_contain_size(&self) -> bool {
        let display = self.get_box().display;
        !display.is_none()
            && !display.is_contents()
            && !display.is_inline_flow()
            && matches!(
                display.inside(),
                DisplayInside::Flow
                    | DisplayInside::FlowRoot
                    | DisplayInside::Flex
                    | DisplayInside::Grid
            )
    }

    /// Sanderling: the containment of this box, from `contain` and from the properties that bring
    /// some with them. <https://drafts.csswg.org/css-contain-2/#contain-property>
    pub fn used_containment(&self) -> Contain {
        let box_style = self.get_box();
        if box_style.contain.is_empty()
            && box_style.content_visibility == ContentVisibility::Visible
            && !box_style.container_type.is_size_container_type()
        {
            return Contain::empty();
        }
        let display = box_style.display;
        if display.is_none() || display.is_contents() {
            return Contain::empty();
        }
        let mut contain = box_style.contain;
        match self.used_content_visibility() {
            ContentVisibility::Visible => {},
            ContentVisibility::Auto => contain |= Contain::LAYOUT | Contain::STYLE | Contain::PAINT,
            ContentVisibility::Hidden => {
                contain |= Contain::LAYOUT | Contain::STYLE | Contain::PAINT | Contain::SIZE
            },
        }
        let container_type = self.used_container_type();
        if container_type.intersects(ContainerType::SIZE) {
            contain |= Contain::STYLE | Contain::SIZE;
        } else if !container_type.is_empty() {
            contain |= Contain::STYLE | Contain::INLINE_SIZE;
        }
        let is_part_of_table = matches!(
            display.inside(),
            DisplayInside::TableRow
                | DisplayInside::TableRowGroup
                | DisplayInside::TableHeaderGroup
                | DisplayInside::TableFooterGroup
                | DisplayInside::TableColumn
                | DisplayInside::TableColumnGroup
        );
        if display.is_inline_flow() || is_part_of_table {
            return contain & Contain::STYLE;
        }
        if !self.can_contain_size() {
            contain &= Contain::LAYOUT | Contain::PAINT | Contain::STYLE;
        }
        contain
    }

    /// Sanderling: whether `mask-image` or `mask-border-source` is anything but `none`.
    pub fn has_mask(&self) -> bool {
        let svg = self.get_svg();
        svg.mask_image.0.iter().any(|image| *image != Image::None)
            || svg.mask_border_source != Image::None
    }
}

impl style_structs::Box {
    /// Whether there is a non-default transform or perspective style set
    pub fn has_transform_or_perspective(&self) -> bool {
        !self.transform.0.is_empty()
            || self.scale != GenericScale::None
            || self.rotate != GenericRotate::None
            || self.translate != GenericTranslate::None
            || self.perspective != Perspective::None
            || self.transform_style == TransformStyle::Preserve3d
    }
}
