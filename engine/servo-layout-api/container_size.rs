/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: what container queries need to know of an element.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use app_units::Au;
use euclid::default::Size2D;
use malloc_size_of_derive::MallocSizeOf;

/// The size of a container in the latest layout.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ContainerSize {
    /// There was no layout with this container yet.
    Unknown,
    /// As before, and the children have no styles until there was one, as those may depend on it.
    Awaited,
    /// A width or height is `None` if queries cannot ask for it.
    Known(Size2D<Option<Au>>),
}

/// The part of an element's style data that is for container queries. Several threads compute
/// styles, so it can be read and changed from all of them.
#[derive(MallocSizeOf)]
pub struct ContainerQueryData {
    #[ignore_malloc_size_of = "Holds no pointers"]
    /// A [`ContainerSize`]. This takes less space for the many elements that are no containers.
    size: AtomicU64,
    /// Whether the style of this element or its pseudo-elements depends on the size of a container.
    depends_on_size: AtomicBool,
}

impl Default for ContainerQueryData {
    fn default() -> Self {
        Self {
            size: AtomicU64::new(Self::UNKNOWN),
            depends_on_size: AtomicBool::new(false),
        }
    }
}

impl ContainerQueryData {
    // Sizes are never negative, so these are none.
    const UNKNOWN: u64 = u64::MAX;
    const AWAITED: u64 = u64::MAX - 1;
    /// A width or height that cannot be asked for. Those of boxes are always smaller.
    const NO_LENGTH: u32 = i32::MAX as u32;

    pub fn size(&self) -> ContainerSize {
        let length = |bits: u32| (bits != Self::NO_LENGTH).then_some(Au(bits as i32));
        match self.size.load(Ordering::Relaxed) {
            Self::UNKNOWN => ContainerSize::Unknown,
            Self::AWAITED => ContainerSize::Awaited,
            size => ContainerSize::Known(Size2D::new(
                length((size >> 32) as u32),
                length(size as u32),
            )),
        }
    }

    pub fn set_size(&self, size: ContainerSize) {
        let length =
            |length: Option<Au>| length.map_or(Self::NO_LENGTH, |length| length.0.max(0) as u32);
        let bits = match size {
            ContainerSize::Unknown => Self::UNKNOWN,
            ContainerSize::Awaited => Self::AWAITED,
            ContainerSize::Known(size) => {
                u64::from(length(size.width)) << 32 | u64::from(length(size.height))
            },
        };
        self.size.store(bits, Ordering::Relaxed);
    }

    pub fn depends_on_size(&self) -> bool {
        self.depends_on_size.load(Ordering::Relaxed)
    }

    pub fn set_depends_on_size(&self) {
        self.depends_on_size.store(true, Ordering::Relaxed);
    }
}
