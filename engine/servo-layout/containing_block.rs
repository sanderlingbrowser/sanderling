/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use app_units::Au;
use malloc_size_of_derive::MallocSizeOf;
use num_traits::Zero;
use servo_arc::Arc as ServoArc;
use style::properties::ComputedValues;

use crate::geom::LogicalVec2;
use crate::sizing::SizeConstraint;
use crate::style_ext::AspectRatio;

/// Whether the block size of a containing block was affected by the percentage quirk.
/// If true, it means the actual block size is indefinite, but it has been overriden
/// with a definite amount, in order to resolve percentages in quirks mode.
/// <https://quirks.spec.whatwg.org/#the-percentage-height-calculation-quirk>
#[derive(Clone, Copy, Debug, Default, MallocSizeOf, PartialEq)]
pub(crate) struct HasQuirkyBlockSize(pub bool);

/// Sanderling: how much of the block size of a container is left for the contents of a box in it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum AvailableBlockSize {
    Definite(Au),
    /// The container grows with its contents, up to a `max-height`.
    AtMost(Au),
    /// The container is as high as its contents.
    Indefinite,
    #[default]
    Unknown,
}

impl From<Option<Au>> for AvailableBlockSize {
    fn from(size: Option<Au>) -> Self {
        size.map_or(Self::Unknown, Self::Definite)
    }
}

/// Represents the set of constraints that we use when computing the min-content
/// and max-content inline sizes of an element.
pub(crate) struct ConstraintSpace<'a> {
    pub maybe_quirky_block_size: SizeConstraint,
    pub has_quirky_block_size: HasQuirkyBlockSize,
    pub style: &'a ComputedValues,
    pub preferred_aspect_ratio: Option<AspectRatio>,
    /// Sanderling: how much of the block size of the containing block is left for the contents.
    /// The lines of a box that is perpendicular to its container are as long as that.
    pub available_block_size: AvailableBlockSize,
    /// Sanderling: see [`LayoutBoxBase::is_container_turned`](crate::layout_box_base::LayoutBoxBase).
    pub is_container_turned: bool,
}

impl<'a> ConstraintSpace<'a> {
    #[inline]
    pub fn new(
        block_size: SizeConstraint,
        style: &'a ComputedValues,
        preferred_aspect_ratio: Option<AspectRatio>,
    ) -> Self {
        Self {
            maybe_quirky_block_size: block_size,
            has_quirky_block_size: HasQuirkyBlockSize(false),
            style,
            preferred_aspect_ratio,
            available_block_size: AvailableBlockSize::Unknown,
            is_container_turned: false,
        }
    }

    pub fn for_turned_container(&self) -> Self {
        Self {
            maybe_quirky_block_size: self.maybe_quirky_block_size,
            has_quirky_block_size: self.has_quirky_block_size,
            style: self.style,
            preferred_aspect_ratio: self.preferred_aspect_ratio,
            available_block_size: self.available_block_size,
            is_container_turned: true,
        }
    }

    #[inline]
    pub fn with_available_block_size(mut self, available_block_size: AvailableBlockSize) -> Self {
        self.available_block_size = available_block_size;
        self
    }

    #[inline]
    pub fn new_quirky(
        quirky_block_size: SizeConstraint,
        style: &'a ComputedValues,
        preferred_aspect_ratio: Option<AspectRatio>,
    ) -> Self {
        Self {
            maybe_quirky_block_size: quirky_block_size,
            has_quirky_block_size: HasQuirkyBlockSize(true),
            style,
            preferred_aspect_ratio,
            available_block_size: AvailableBlockSize::Unknown,
            is_container_turned: false,
        }
    }
}

#[inline]
fn inline_stretch_size(inline_size: Option<Au>, inline_pbm_sum: Au) -> Option<Au> {
    inline_size.map(|size| Au::zero().max(size - inline_pbm_sum))
}

#[inline]
fn block_stretch_size(
    maybe_quirky_block_size: Option<Au>,
    has_quirky_block_size: HasQuirkyBlockSize,
    block_pbm_sum: Au,
) -> Option<Au> {
    if has_quirky_block_size.0 {
        // The actual block size of the containing block is indefinite,
        // but the value was overridden in order to resolve percentages.
        // However, now we are resolving `stretch` instead of a percentage.
        return None;
    }
    maybe_quirky_block_size.map(|size| Au::zero().max(size - block_pbm_sum))
}

#[derive(Default)]
pub(crate) struct IndefiniteContainingBlockSize {
    pub inline_size: Option<Au>,
    pub maybe_quirky_block_size: Option<Au>,
    pub has_quirky_block_size: HasQuirkyBlockSize,
}

impl IndefiniteContainingBlockSize {
    #[inline]
    pub fn new(inline_size: Option<Au>, block_size: Option<Au>) -> Self {
        Self {
            inline_size,
            maybe_quirky_block_size: block_size,
            has_quirky_block_size: HasQuirkyBlockSize(false),
        }
    }

    #[inline]
    pub fn block_size(&self) -> Option<Au> {
        if self.has_quirky_block_size.0 {
            None
        } else {
            self.maybe_quirky_block_size
        }
    }

    #[inline]
    pub fn as_logical_vec2(&self) -> LogicalVec2<Option<Au>> {
        LogicalVec2 {
            inline: self.inline_size,
            block: self.block_size(),
        }
    }
}

/// A variant of [`ContainingBlock`] that allows an indefinite inline size.
/// Useful for code that is shared for both layout (where we know the inline size
/// of the containing block) and intrinsic sizing (where we don't know it).
pub(crate) struct IndefiniteContainingBlock<'a> {
    pub size: IndefiniteContainingBlockSize,
    pub style: &'a ComputedValues,
}

impl IndefiniteContainingBlock<'_> {
    #[inline]
    pub fn block_stretch_size(&self, block_pbm_sum: Au) -> Option<Au> {
        block_stretch_size(
            self.size.maybe_quirky_block_size,
            self.size.has_quirky_block_size,
            block_pbm_sum,
        )
    }

    #[inline]
    pub fn block_size(&self) -> Option<Au> {
        self.size.block_size()
    }

    #[inline]
    pub fn maybe_quirky_block_size(&self) -> Option<Au> {
        self.size.maybe_quirky_block_size
    }

    #[inline]
    pub fn has_quirky_block_size(&self) -> bool {
        self.size.has_quirky_block_size.0
    }
}

impl From<&ContainingBlockSize> for IndefiniteContainingBlockSize {
    fn from(size: &ContainingBlockSize) -> Self {
        Self {
            inline_size: Some(size.inline_size),
            maybe_quirky_block_size: size.maybe_quirky_block_size.to_definite(),
            has_quirky_block_size: size.has_quirky_block_size,
        }
    }
}

impl<'a> From<&ConstraintSpace<'a>> for IndefiniteContainingBlock<'a> {
    fn from(constraint_space: &ConstraintSpace<'a>) -> Self {
        Self {
            size: IndefiniteContainingBlockSize {
                inline_size: None,
                maybe_quirky_block_size: constraint_space.maybe_quirky_block_size.to_definite(),
                has_quirky_block_size: constraint_space.has_quirky_block_size,
            },
            style: constraint_space.style,
        }
    }
}

impl<'a> From<&'_ ContainingBlock<'a>> for IndefiniteContainingBlock<'a> {
    fn from(containing_block: &ContainingBlock<'a>) -> Self {
        Self {
            size: (&containing_block.size).into(),
            style: containing_block.style,
        }
    }
}

impl<'a> From<&'_ DefiniteContainingBlock<'a>> for IndefiniteContainingBlock<'a> {
    fn from(containing_block: &DefiniteContainingBlock<'a>) -> Self {
        Self {
            size: IndefiniteContainingBlockSize {
                inline_size: Some(containing_block.size.inline),
                maybe_quirky_block_size: Some(containing_block.size.block),
                has_quirky_block_size: HasQuirkyBlockSize(false),
            },
            style: containing_block.style,
        }
    }
}

#[derive(Clone, Debug, MallocSizeOf, PartialEq)]
pub(crate) struct ContainingBlockSize {
    pub inline_size: Au,
    pub maybe_quirky_block_size: SizeConstraint,
    pub has_quirky_block_size: HasQuirkyBlockSize,
}

impl ContainingBlockSize {
    #[inline]
    pub fn new(inline_size: Au, block_size: SizeConstraint) -> Self {
        Self {
            inline_size,
            maybe_quirky_block_size: block_size,
            has_quirky_block_size: HasQuirkyBlockSize(false),
        }
    }

    #[inline]
    pub fn new_quirky(inline_size: Au, quirky_block_size: SizeConstraint) -> Self {
        Self {
            inline_size,
            maybe_quirky_block_size: quirky_block_size,
            has_quirky_block_size: HasQuirkyBlockSize(true),
        }
    }

    #[inline]
    pub fn block_size(&self) -> Option<Au> {
        if self.has_quirky_block_size.0 {
            None
        } else {
            self.maybe_quirky_block_size.to_definite()
        }
    }
}

pub(crate) struct ContainingBlock<'a> {
    pub size: ContainingBlockSize,
    pub style: &'a ComputedValues,
}

impl ContainingBlock<'_> {
    #[inline]
    pub fn inline_size(&self) -> Au {
        self.size.inline_size
    }

    #[inline]
    pub fn block_size(&self) -> Option<Au> {
        self.size.block_size()
    }

    #[inline]
    pub fn maybe_quirky_block_size(&self) -> SizeConstraint {
        self.size.maybe_quirky_block_size
    }

    #[inline]
    pub fn inline_stretch_size(&self, inline_pbm_sum: Au) -> Option<Au> {
        inline_stretch_size(Some(self.size.inline_size), inline_pbm_sum)
    }

    #[inline]
    pub fn block_stretch_size(&self, block_pbm_sum: Au) -> Option<Au> {
        block_stretch_size(
            self.size.maybe_quirky_block_size.to_definite(),
            self.size.has_quirky_block_size,
            block_pbm_sum,
        )
    }

    /// Sanderling: how long the lines of a box can be that is perpendicular to this container.
    pub fn available_block_size(&self, block_pbm_sum: Au) -> AvailableBlockSize {
        if self.size.has_quirky_block_size.0 {
            return AvailableBlockSize::Indefinite;
        }
        match self.size.maybe_quirky_block_size {
            SizeConstraint::Definite(size) => {
                AvailableBlockSize::Definite(Au::zero().max(size - block_pbm_sum))
            },
            SizeConstraint::MinMax(min, Some(max)) => {
                AvailableBlockSize::AtMost(Au::zero().max(max.max(min) - block_pbm_sum))
            },
            SizeConstraint::MinMax(_, None) => AvailableBlockSize::Indefinite,
        }
    }

    #[inline]
    pub fn has_quirky_block_size(&self) -> bool {
        self.size.has_quirky_block_size.0
    }
}

pub(crate) struct DefiniteContainingBlock<'a> {
    pub size: LogicalVec2<Au>,
    pub style: &'a ServoArc<ComputedValues>,
}

impl<'a> From<&'_ DefiniteContainingBlock<'a>> for ContainingBlock<'a> {
    fn from(definite: &DefiniteContainingBlock<'a>) -> Self {
        ContainingBlock {
            size: ContainingBlockSize {
                inline_size: definite.size.inline,
                maybe_quirky_block_size: SizeConstraint::Definite(definite.size.block),
                has_quirky_block_size: HasQuirkyBlockSize(false),
            },
            style: definite.style,
        }
    }
}
