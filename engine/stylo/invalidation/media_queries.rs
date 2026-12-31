/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Code related to the invalidation of media-query-affected rules.

use crate::FxHashSet;
use crate::context::QuirksMode;
use crate::derives::*;
use crate::device::Device;
use crate::shared_lock::SharedRwLockReadGuard;
use crate::stylesheets::{CustomMediaMap, DocumentRule, ImportRule, MediaRule};
use crate::stylesheets::{NestedRuleIterationCondition, StylesheetContents, SupportsRule};
use malloc_size_of::{MallocSizeOf, MallocSizeOfOps};

/// A key for a given media query result.
///
/// NOTE: It happens to be the case that all the media lists we care about
/// happen to have a stable address, so we can just use an opaque pointer to
/// represent them.
///
/// Also, note that right now when a rule or stylesheet is removed, we do a full
/// style flush, so there's no need to worry about other item created with the
/// same pointer address.
///
/// If this changes, though, we may need to remove the item from the cache if
/// present before it goes away.
#[derive(Clone, Copy, Debug, Eq, Hash, MallocSizeOf, PartialEq)]
pub struct MediaListKey(usize);

impl MediaListKey {
    /// Create a MediaListKey from a raw usize.
    pub fn from_raw(k: usize) -> Self {
        MediaListKey(k)
    }
}

/// A trait to get a given `MediaListKey` for a given item that can hold a
/// `MediaList`.
pub trait ToMediaListKey: Sized {
    /// Get a `MediaListKey` for this item. This key needs to uniquely identify
    /// the item.
    #[inline]
    fn to_media_list_key(&self) -> MediaListKey {
        MediaListKey(self as *const Self as usize)
    }
}

impl ToMediaListKey for StylesheetContents {}
impl ToMediaListKey for ImportRule {}
impl ToMediaListKey for MediaRule {}

/// Sanderling: Maximum effective `MediaListKey` entries kept inline before spilling to
/// a heap-allocated `FxHashSet`. Covers almost all stylesheets/iframes/shadow roots with
/// zero heap allocation and cache-local linear scan instead of `hashbrown` probing.
const INLINE_MEDIA_LIST_CAPACITY: usize = 16;

#[derive(Clone, Debug)]
enum EffectiveMediaQueryStorage {
    Inline {
        items: [MediaListKey; INLINE_MEDIA_LIST_CAPACITY],
        len: u8,
    },
    Spilled(Box<FxHashSet<MediaListKey>>),
}

/// A struct that holds the result of a media query evaluation pass for the
/// media queries that evaluated successfully.
#[derive(Clone, Debug)]
pub struct EffectiveMediaQueryResults {
    /// Sanderling: Compact inline storage for `<= 16` effective media lists, spilling to
    /// `Box<FxHashSet<MediaListKey>>` only for stylesheets with many matching `@media` rules.
    storage: EffectiveMediaQueryStorage,
}

impl Default for EffectiveMediaQueryResults {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl MallocSizeOf for EffectiveMediaQueryResults {
    fn size_of(&self, ops: &mut MallocSizeOfOps) -> usize {
        match self.storage {
            EffectiveMediaQueryStorage::Inline { .. } => 0,
            EffectiveMediaQueryStorage::Spilled(ref set) => set.size_of(ops),
        }
    }
}

impl PartialEq for EffectiveMediaQueryResults {
    fn eq(&self, other: &Self) -> bool {
        if self.len() != other.len() {
            return false;
        }
        match (&self.storage, &other.storage) {
            (
                EffectiveMediaQueryStorage::Inline { items: a, len: la },
                EffectiveMediaQueryStorage::Inline { items: b, len: lb },
            ) => {
                let b_slice = &b[..*lb as usize];
                a[..*la as usize].iter().all(|k| b_slice.contains(k))
            },
            (
                EffectiveMediaQueryStorage::Spilled(a),
                EffectiveMediaQueryStorage::Spilled(b),
            ) => a == b,
            (
                EffectiveMediaQueryStorage::Inline { items, len },
                EffectiveMediaQueryStorage::Spilled(set),
            )
            | (
                EffectiveMediaQueryStorage::Spilled(set),
                EffectiveMediaQueryStorage::Inline { items, len },
            ) => items[..*len as usize].iter().all(|k| set.contains(k)),
        }
    }
}

impl EffectiveMediaQueryResults {
    /// Trivially constructs an empty `EffectiveMediaQueryResults`.
    #[inline]
    pub fn new() -> Self {
        Self {
            storage: EffectiveMediaQueryStorage::Inline {
                items: [MediaListKey(0); INLINE_MEDIA_LIST_CAPACITY],
                len: 0,
            },
        }
    }

    #[inline]
    fn len(&self) -> usize {
        match self.storage {
            EffectiveMediaQueryStorage::Inline { len, .. } => len as usize,
            EffectiveMediaQueryStorage::Spilled(ref set) => set.len(),
        }
    }

    /// Resets the results, using an empty key.
    #[inline]
    pub fn clear(&mut self) {
        match self.storage {
            EffectiveMediaQueryStorage::Inline { ref mut len, .. } => *len = 0,
            EffectiveMediaQueryStorage::Spilled(ref mut set) => set.clear(),
        }
    }

    /// Returns whether a given item was known to be effective when the results
    /// were cached.
    #[inline]
    pub fn was_effective<T>(&self, item: &T) -> bool
    where
        T: ToMediaListKey,
    {
        let key = item.to_media_list_key();
        match self.storage {
            EffectiveMediaQueryStorage::Inline { ref items, len } => {
                items[..len as usize].contains(&key)
            },
            EffectiveMediaQueryStorage::Spilled(ref set) => set.contains(&key),
        }
    }

    /// Notices that an effective item has been seen, and caches it as matching.
    #[inline]
    pub fn saw_effective<T>(&mut self, item: &T)
    where
        T: ToMediaListKey,
    {
        // NOTE(emilio): We can't assert that we don't cache the same item twice
        // because of stylesheet reusing... shrug.
        let key = item.to_media_list_key();
        match self.storage {
            EffectiveMediaQueryStorage::Inline {
                ref mut items,
                ref mut len,
            } => {
                let count = *len as usize;
                if items[..count].contains(&key) {
                    return;
                }
                if count < INLINE_MEDIA_LIST_CAPACITY {
                    items[count] = key;
                    *len = (count + 1) as u8;
                    return;
                }
            },
            EffectiveMediaQueryStorage::Spilled(ref mut set) => {
                set.insert(key);
                return;
            },
        }
        self.spill_and_insert(key);
    }

    #[cold]
    #[inline(never)]
    fn spill_and_insert(&mut self, key: MediaListKey) {
        let mut set = FxHashSet::with_capacity_and_hasher(
            INLINE_MEDIA_LIST_CAPACITY * 2,
            Default::default(),
        );
        if let EffectiveMediaQueryStorage::Inline { ref items, len } = self.storage {
            set.extend(items[..len as usize].iter().copied());
        }
        set.insert(key);
        self.storage = EffectiveMediaQueryStorage::Spilled(Box::new(set));
    }
}

/// A filter that filters over effective rules, but allowing all potentially
/// effective `@media` rules.
pub struct PotentiallyEffectiveMediaRules;

impl NestedRuleIterationCondition for PotentiallyEffectiveMediaRules {
    fn process_import(
        _: &SharedRwLockReadGuard,
        _: &Device,
        _: QuirksMode,
        _: &CustomMediaMap,
        _: &ImportRule,
    ) -> bool {
        true
    }

    fn process_media(
        _: &SharedRwLockReadGuard,
        _: &Device,
        _: QuirksMode,
        _: &CustomMediaMap,
        _: &MediaRule,
    ) -> bool {
        true
    }

    /// Whether we should process the nested rules in a given `@-moz-document` rule.
    fn process_document(
        guard: &SharedRwLockReadGuard,
        device: &Device,
        quirks_mode: QuirksMode,
        rule: &DocumentRule,
    ) -> bool {
        use crate::stylesheets::EffectiveRules;
        EffectiveRules::process_document(guard, device, quirks_mode, rule)
    }

    /// Whether we should process the nested rules in a given `@supports` rule.
    fn process_supports(
        guard: &SharedRwLockReadGuard,
        device: &Device,
        quirks_mode: QuirksMode,
        rule: &SupportsRule,
    ) -> bool {
        use crate::stylesheets::EffectiveRules;
        EffectiveRules::process_supports(guard, device, quirks_mode, rule)
    }
}
