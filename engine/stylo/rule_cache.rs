/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! A cache from rule node to computed values, in order to cache reset
//! properties.

use crate::FxHashMap;
use crate::computed_value_flags::ComputedValueFlags;
use crate::context::CascadeInputs;
use crate::logical_geometry::WritingMode;
use crate::properties::{ComputedValues, StyleBuilder};
use crate::rule_tree::{RuleCascadeFlags, StrongRuleNode};
use crate::selector_parser::PseudoElement;
use crate::shared_lock::StylesheetGuards;
use crate::values::computed::{Context, NonNegativeLength};
use crate::values::specified::color::ColorSchemeFlags;
use hashbrown::hash_map::EntryRef;
use servo_arc::Arc;
use std::ptr;
use std::sync::atomic::{AtomicPtr, Ordering};

/// Sanderling: Maximum entries retained in a persistent cross-reflow `RuleCache`.
const MAX_RULE_CACHE_ENTRIES: usize = 4096;

/// Sanderling: Number of 2-way sets in `PersistentMpc` (1024 × 2 = 2048 slots).
const MPC_NUM_SETS: usize = 1024;
const MPC_SET_MASK: usize = MPC_NUM_SETS - 1;

/// Sanderling: Maximum newly cascaded primary styles buffered per Rayon worker thread
/// for post-traversal merging into `PersistentMpc`.
pub const PARALLEL_MPC_PENDING_CAP: usize = 256;

const COND_FONT_SIZE: u8 = 1 << 0;
const COND_LINE_HEIGHT: u8 = 1 << 1;
const COND_COLOR_SCHEME: u8 = 1 << 2;
const COND_WRITING_MODE: u8 = 1 << 3;

#[inline]
fn rule_cache_uncacheable_flags() -> ComputedValueFlags {
    ComputedValueFlags::USES_CONTAINER_UNITS
        | ComputedValueFlags::USES_SIBLING_COUNT
        | ComputedValueFlags::USES_SIBLING_INDEX
        | ComputedValueFlags::USES_ELEMENT_SCOPED_RANDOM
        | ComputedValueFlags::DEPENDS_ON_SELF_FONT_METRICS
        | ComputedValueFlags::DEPENDS_ON_INHERITED_FONT_METRICS
}

#[inline]
fn mpc_uncacheable_flags() -> ComputedValueFlags {
    rule_cache_uncacheable_flags() | ComputedValueFlags::IS_ROOT_ELEMENT_STYLE
}

/// The conditions for caching and matching a style in the rule cache.
#[derive(Clone, Debug, Default)]
pub struct RuleCacheConditions {
    uncacheable: bool,
    font_size: Option<NonNegativeLength>,
    line_height: Option<NonNegativeLength>,
    writing_mode: Option<WritingMode>,
    color_scheme: Option<ColorSchemeFlags>,
}

impl RuleCacheConditions {
    /// Sets the style as depending in the font-size value.
    pub fn set_font_size_dependency(&mut self, font_size: NonNegativeLength) {
        debug_assert!(self.font_size.is_none_or(|f| f == font_size));
        self.font_size = Some(font_size);
    }

    /// Sets the style as depending in the line-height value.
    pub fn set_line_height_dependency(&mut self, line_height: NonNegativeLength) {
        debug_assert!(self.line_height.is_none_or(|l| l == line_height));
        self.line_height = Some(line_height);
    }

    /// Sets the style as depending in the color-scheme property value.
    pub fn set_color_scheme_dependency(&mut self, color_scheme: ColorSchemeFlags) {
        debug_assert!(self.color_scheme.is_none_or(|cs| cs == color_scheme));
        self.color_scheme = Some(color_scheme);
    }

    /// Sets the style as uncacheable.
    pub fn set_uncacheable(&mut self) {
        self.uncacheable = true;
    }

    /// Sets the style as depending in the writing-mode value `writing_mode`.
    pub fn set_writing_mode_dependency(&mut self, writing_mode: WritingMode) {
        debug_assert!(self.writing_mode.is_none_or(|wm| wm == writing_mode));
        self.writing_mode = Some(writing_mode);
    }

    /// Returns whether the current style's reset properties are cacheable.
    fn cacheable(&self) -> bool {
        !self.uncacheable
    }
}

/// Sanderling: Compact packed condition representation (12 bytes instead of 20 bytes)
/// with a 1-byte bitmask allowing a single-branch fast path when no dependencies exist.
#[derive(Debug)]
struct CachedConditions {
    font_size: NonNegativeLength,
    line_height: NonNegativeLength,
    color_scheme: ColorSchemeFlags,
    writing_mode: WritingMode,
    mask: u8,
}

impl CachedConditions {
    #[inline]
    fn from_conditions(conditions: &RuleCacheConditions) -> Self {
        let mut mask = 0u8;
        let font_size = match conditions.font_size {
            Some(fs) => {
                mask |= COND_FONT_SIZE;
                fs
            },
            None => NonNegativeLength::new(0.0),
        };
        let line_height = match conditions.line_height {
            Some(lh) => {
                mask |= COND_LINE_HEIGHT;
                lh
            },
            None => NonNegativeLength::new(0.0),
        };
        let color_scheme = match conditions.color_scheme {
            Some(cs) => {
                mask |= COND_COLOR_SCHEME;
                cs
            },
            None => ColorSchemeFlags::empty(),
        };
        let writing_mode = match conditions.writing_mode {
            Some(wm) => {
                mask |= COND_WRITING_MODE;
                wm
            },
            None => WritingMode::empty(),
        };
        Self {
            font_size,
            line_height,
            color_scheme,
            writing_mode,
            mask,
        }
    }

    /// Returns whether `style` matches the conditions.
    #[inline]
    fn matches(&self, cached_style: &ComputedValues, style: &StyleBuilder) -> bool {
        if cached_style.effective_zoom != style.effective_zoom {
            return false;
        }

        if (cached_style.flags ^ style.flags())
            .intersects(ComputedValueFlags::IS_IN_APPEARANCE_BASE_SUBTREE)
        {
            return false;
        }

        if self.mask == 0 {
            return true;
        }

        self.matches_conditions(style)
    }

    #[inline]
    fn matches_conditions(&self, style: &StyleBuilder) -> bool {
        if self.mask & COND_FONT_SIZE != 0
            && style.get_font().slow_clone_font_size().computed_size != self.font_size
        {
            return false;
        }

        if self.mask & COND_LINE_HEIGHT != 0 {
            let new_line_height =
                style
                    .device
                    .calc_line_height(style.get_font(), style.writing_mode, None);
            if new_line_height != self.line_height {
                return false;
            }
        }

        if self.mask & COND_COLOR_SCHEME != 0
            && style.get_inherited_ui().color_scheme_bits() != self.color_scheme
        {
            return false;
        }

        if self.mask & COND_WRITING_MODE != 0 && style.writing_mode != self.writing_mode {
            return false;
        }

        true
    }
}

struct RuleCacheEntry {
    conditions: CachedConditions,
    style: Arc<ComputedValues>,
}

/// Sanderling: Inline-first bucket storing the overwhelmingly common first entry directly
/// inside the hash table slot without `SmallVec` spilled/length branching, overflowing to a
/// boxed `Vec` only when multiple distinct condition sets share one `StrongRuleNode`.
struct RuleCacheBucket {
    first: RuleCacheEntry,
    extra: Option<Box<Vec<RuleCacheEntry>>>,
}

/// A TLS cache from rules matched to computed values.
pub struct RuleCache {
    // FIXME(emilio): Consider using LRUCache or something like that?
    map: FxHashMap<StrongRuleNode, RuleCacheBucket>,
    /// Sanderling: Style cache epoch matching `Stylist::style_cache_epoch()` when persisted
    /// across reflows.
    epoch: u64,
}

impl Default for RuleCache {
    fn default() -> Self {
        Self::new()
    }
}

impl RuleCache {
    /// Creates an empty `RuleCache`.
    pub fn new() -> Self {
        Self {
            map: FxHashMap::default(),
            epoch: 0,
        }
    }

    /// Sanderling: Returns the number of rule-node keys currently stored in this cache.
    #[inline]
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// Sanderling: Returns whether this cache is empty.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Sanderling: Clears all cached entries while retaining the underlying map capacity.
    #[inline]
    pub fn clear(&mut self) {
        if !self.map.is_empty() {
            self.map.clear();
        }
    }

    /// Sanderling: Ensures this cache matches `epoch`, clearing stale entries if the epoch
    /// has advanced.
    #[inline]
    pub fn sync_epoch(&mut self, epoch: u64) {
        if self.epoch != epoch {
            self.clear();
            self.epoch = epoch;
        }
    }

    /// Walk the rule tree and return a rule node for using as the key
    /// for rule cache.
    ///
    /// It currently skips animation / style attribute / preshint rules when they don't contain any
    /// declaration of a reset property. We don't skip other levels because walking the whole
    /// parent chain can be expensive.
    ///
    /// TODO(emilio): Measure this, this was not super-well measured for performance (this was done
    /// for memory in bug 1427681)... Walking the rule tree might be worth it if we hit the cache
    /// enough?
    #[inline]
    fn get_rule_node_for_cache<'r>(
        guards: &StylesheetGuards,
        mut rule_node: Option<&'r StrongRuleNode>,
    ) -> Option<&'r StrongRuleNode> {
        use crate::rule_tree::CascadeOrigin;
        while let Some(node) = rule_node {
            let priority = node.cascade_priority();
            let cascade_level = priority.cascade_level();
            let should_try_to_skip = cascade_level.is_animation()
                || cascade_level.origin() == CascadeOrigin::PresHints
                || priority.layer_order().is_style_attribute_layer();
            if !should_try_to_skip {
                break;
            }
            if let Some(source) = node.style_source() {
                let decls = source.get().read_with(cascade_level.guard(guards));
                if decls.contains_any_reset() {
                    break;
                }
            }
            rule_node = node.parent();
        }
        rule_node
    }

    /// Finds a node in the properties matched cache.
    ///
    /// This needs to receive a `StyleBuilder` with the `early` properties
    /// already applied.
    #[inline]
    pub fn find(&self, guards: &StylesheetGuards, context: &Context) -> Option<&ComputedValues> {
        // Sanderling: Fast early-out when empty (e.g. fresh parallel worker contexts).
        if self.map.is_empty() {
            return None;
        }

        // A pseudo-element with property restrictions can result in different
        // computed values if it's also used for a non-pseudo.
        if context
            .builder
            .pseudo
            .is_some_and(|p| !p.property_restriction().is_empty())
        {
            return None;
        }

        if context
            .included_cascade_flags
            .contains(RuleCascadeFlags::STARTING_STYLE)
        {
            // We don't want to cache nor include starting-style rules.
            return None;
        }

        let rules = context.builder.rules.as_ref();
        let rules = Self::get_rule_node_for_cache(guards, rules)?;
        let bucket = self.map.get(rules)?;

        // Sanderling: Fast-path the overwhelmingly common first inline entry directly
        // without slice iteration or `SmallVec` spilled/length branching.
        if bucket
            .first
            .conditions
            .matches(&bucket.first.style, &context.builder)
        {
            debug!(
                "Using cached reset style with conditions {:?}",
                bucket.first.conditions
            );
            return Some(&*bucket.first.style);
        }

        if let Some(ref extra) = bucket.extra {
            for entry in extra.iter() {
                if entry.conditions.matches(&entry.style, &context.builder) {
                    debug!(
                        "Using cached reset style with conditions {:?}",
                        entry.conditions
                    );
                    return Some(&*entry.style);
                }
            }
        }
        None
    }

    /// Inserts a node into the rules cache if possible.
    ///
    /// Returns whether the style was inserted into the cache.
    pub fn insert_if_possible(
        &mut self,
        guards: &StylesheetGuards,
        style: &Arc<ComputedValues>,
        pseudo: Option<&PseudoElement>,
        inputs: &CascadeInputs,
        conditions: &RuleCacheConditions,
    ) -> bool {
        if !conditions.cacheable() {
            return false;
        }

        // A pseudo-element with property restrictions can result in different computed values if
        // it's also used for a non-pseudo.
        // TODO: we could consider inserting them and just checking the builder like we do for zoom.
        if pseudo.is_some_and(|p| !p.property_restriction().is_empty()) {
            return false;
        }

        // Don't insert @starting-style styles in the cache, for the same reason.
        if inputs
            .included_cascade_flags
            .contains(RuleCascadeFlags::STARTING_STYLE)
        {
            return false;
        }

        // Sanderling: Exclude styles that depend on element attributes, container units,
        // tree-counting functions, element-scoped random(), or font metrics from
        // cross-reflow RuleCache persistence.
        if style.attribute_references.is_some()
            || style.flags.intersects(rule_cache_uncacheable_flags())
        {
            return false;
        }

        let rules = match Self::get_rule_node_for_cache(guards, style.rules.as_ref()) {
            Some(r) => r,
            None => return false,
        };

        // Sanderling: Do not retain short-lived animation/transition rule nodes across reflows.
        if rules.cascade_level().is_animation() {
            return false;
        }

        // Sanderling: Bound persistent cross-reflow RuleCache growth while retaining capacity.
        if self.map.len() >= MAX_RULE_CACHE_ENTRIES && !self.map.contains_key(rules) {
            self.map.clear();
        }

        // Sanderling: Mark any style-attribute declaration block along `rules` as
        // cached-immutable so CSSOM mutations perform copy-on-write cloning.
        rules.mark_cached_immutable(guards);

        debug!(
            "Inserting cached reset style with conditions {:?}",
            conditions
        );
        let entry = RuleCacheEntry {
            conditions: CachedConditions::from_conditions(conditions),
            style: style.clone(),
        };
        // Sanderling: Use `entry_ref` so inserting an additional condition set into an
        // existing bucket avoids an atomic `StrongRuleNode` clone/drop pair.
        match self.map.entry_ref(rules) {
            EntryRef::Occupied(mut occupied) => {
                occupied
                    .get_mut()
                    .extra
                    .get_or_insert_with(|| Box::new(Vec::with_capacity(2)))
                    .push(entry);
            },
            EntryRef::Vacant(vacant) => {
                vacant.insert(RuleCacheBucket {
                    first: entry,
                    extra: None,
                });
            },
        }
        true
    }
}

/// Sanderling: Lookup key for the Tier 1 persistent cross-reflow Matched Properties Cache (MPC).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MpcKey {
    /// Raw pointer identity of the primary `StrongRuleNode`.
    pub rule_node_ptr: usize,
    /// Raw pointer identity of the inheritance `parent_style` `ComputedValues`.
    pub parent_style_ptr: usize,
    /// Cascade input flags (`ComputedValueFlags::for_cascade_inputs().bits()`).
    pub input_flags: u32,
    /// Element adjustment class (`0` = normal HTML, `1` = `SPECIAL_HTML_ELEMENTS`, `2` = `<select>`).
    pub element_adjust_class: u8,
}

impl MpcKey {
    /// Mixes key fields into a well-distributed set index in `0..MPC_NUM_SETS`.
    #[inline]
    fn set_index(&self) -> usize {
        let mut h = (self.rule_node_ptr >> 3) as u64;
        h ^= ((self.parent_style_ptr >> 3) as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        h ^= ((self.input_flags as u64) << 8) | (self.element_adjust_class as u64);
        h ^= h >> 30;
        h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        h ^= h >> 27;
        (h as usize) & MPC_SET_MASK
    }
}

/// Sanderling: A single cached primary-style entry for [`PersistentMpc`], holding strong
/// references to `rule_node` and `parent_style` to prevent pointer ABA across reflows.
pub struct MpcEntry {
    /// Kept alive so `rule_node.raw_ptr()` cannot be freed or reused (zero ABA).
    rule_node: StrongRuleNode,
    /// Kept alive so `&*parent_style as *const _` cannot be freed or reused (zero ABA).
    parent_style: Arc<ComputedValues>,
    /// The cached full primary `ComputedValues`.
    computed_values: Arc<ComputedValues>,
    input_flags: u32,
    element_adjust_class: u8,
}

static_assertions::assert_impl_all!(MpcEntry: Send, Sync);

impl MpcEntry {
    /// Creates a new `MpcEntry` for `(rule_node, parent_style, computed_values, input_flags,
    /// element_adjust_class)`.
    #[inline]
    pub fn new(
        rule_node: StrongRuleNode,
        parent_style: Arc<ComputedValues>,
        computed_values: Arc<ComputedValues>,
        input_flags: u32,
        element_adjust_class: u8,
    ) -> Self {
        Self {
            rule_node,
            parent_style,
            computed_values,
            input_flags,
            element_adjust_class,
        }
    }

    /// Returns the lookup key corresponding to this entry.
    #[inline]
    pub fn key(&self) -> MpcKey {
        MpcKey {
            rule_node_ptr: self.rule_node.raw_ptr(),
            parent_style_ptr: &*self.parent_style as *const ComputedValues as usize,
            input_flags: self.input_flags,
            element_adjust_class: self.element_adjust_class,
        }
    }

    /// Returns whether this entry matches `key`.
    #[inline]
    pub fn matches(&self, key: &MpcKey) -> bool {
        self.rule_node.raw_ptr() == key.rule_node_ptr
            && (&*self.parent_style as *const ComputedValues as usize) == key.parent_style_ptr
            && self.input_flags == key.input_flags
            && self.element_adjust_class == key.element_adjust_class
    }
}

#[derive(Default)]
struct MpcSet {
    slots: [Option<MpcEntry>; 2],
    next_victim: u8,
}

/// Sanderling: Fixed-size, 2-way set-associative Blink-style persistent cross-reflow
/// Matched Properties Cache (2048 slots) mapping `(StrongRuleNode, parent_style, input_flags,
/// element_adjust_class)` directly to a complete `Arc<ComputedValues>`.
///
/// Backing storage is lazily allocated on first insertion so unused/placeholder instances
/// consume zero heap memory.
#[derive(Default)]
pub struct PersistentMpc {
    sets: Box<[MpcSet]>,
    epoch: u64,
    populated: bool,
}

impl PersistentMpc {
    /// Creates an empty `PersistentMpc` without allocating backing slots until first insert.
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns whether a computed primary `ComputedValues` is sound to store in the MPC.
    #[inline]
    pub fn is_style_cacheable(style: &ComputedValues) -> bool {
        style.attribute_references.is_none()
            && style.visited_style().is_none()
            && !style.flags.intersects(mpc_uncacheable_flags())
    }

    /// Clears all entries in O(1) when already empty, dropping held `StrongRuleNode` and
    /// `Arc<ComputedValues>` references while preserving the allocated slot array.
    #[inline]
    pub fn clear(&mut self) {
        if !self.populated {
            return;
        }
        for set in self.sets.iter_mut() {
            set.slots[0] = None;
            set.slots[1] = None;
            set.next_victim = 0;
        }
        self.populated = false;
    }

    /// Ensures this cache matches `epoch`, clearing stale entries if the epoch has advanced.
    #[inline]
    pub fn sync_epoch(&mut self, epoch: u64) {
        if self.epoch != epoch {
            self.clear();
            self.epoch = epoch;
        }
    }

    /// Looks up a cached full primary `ComputedValues` for `key` at `current_epoch`.
    /// Lock-free and safe to call concurrently from Rayon workers on a shared `&PersistentMpc`.
    #[inline]
    pub fn lookup(&self, current_epoch: u64, key: &MpcKey) -> Option<Arc<ComputedValues>> {
        if !self.populated || self.epoch != current_epoch {
            return None;
        }
        debug_assert_eq!(self.sets.len(), MPC_NUM_SETS);
        let set = &self.sets[key.set_index()];
        if let Some(ref entry) = set.slots[0]
            && entry.matches(key)
        {
            return Some(entry.computed_values.clone());
        }
        if let Some(ref entry) = set.slots[1]
            && entry.matches(key)
        {
            return Some(entry.computed_values.clone());
        }
        None
    }

    #[inline]
    fn insert_entry_unchecked(&mut self, new_entry: MpcEntry) {
        let key = new_entry.key();
        let set = &mut self.sets[key.set_index()];
        if set.slots[0].as_ref().is_none_or(|e| e.matches(&key)) {
            set.slots[0] = Some(new_entry);
            set.next_victim = 1;
        } else if set.slots[1].as_ref().is_none_or(|e| e.matches(&key)) {
            set.slots[1] = Some(new_entry);
            set.next_victim = 0;
        } else {
            let victim = (set.next_victim & 1) as usize;
            set.slots[victim] = Some(new_entry);
            set.next_victim = (victim ^ 1) as u8;
        }
        self.populated = true;
    }

    /// Inserts a full primary `ComputedValues` into the 2-way set for `(rule_node, parent_style,
    /// input_flags, element_adjust_class)`.
    pub fn insert(
        &mut self,
        current_epoch: u64,
        rule_node: StrongRuleNode,
        parent_style: Arc<ComputedValues>,
        computed_values: Arc<ComputedValues>,
        input_flags: u32,
        element_adjust_class: u8,
    ) {
        if self.epoch != current_epoch {
            self.clear();
            self.epoch = current_epoch;
        }
        if self.sets.is_empty() {
            self.sets = (0..MPC_NUM_SETS)
                .map(|_| MpcSet::default())
                .collect::<Vec<_>>()
                .into_boxed_slice();
        }
        self.insert_entry_unchecked(MpcEntry::new(
            rule_node,
            parent_style,
            computed_values,
            input_flags,
            element_adjust_class,
        ));
    }

    /// Sanderling: Merges a batch of `MpcEntry` items collected by parallel Rayon workers into
    /// this cache at `current_epoch`, allocating the backing sets at most once.
    pub fn insert_batch(
        &mut self,
        current_epoch: u64,
        entries: impl IntoIterator<Item = MpcEntry>,
    ) {
        let mut iter = entries.into_iter().peekable();
        if iter.peek().is_none() {
            return;
        }
        if self.epoch != current_epoch {
            self.clear();
            self.epoch = current_epoch;
        }
        if self.sets.is_empty() {
            self.sets = (0..MPC_NUM_SETS)
                .map(|_| MpcSet::default())
                .collect::<Vec<_>>()
                .into_boxed_slice();
        }
        for entry in iter {
            self.insert_entry_unchecked(entry);
        }
    }
}

/// Sanderling: Lock-free read-only slot on `SharedStyleContext` allowing parallel Rayon worker
/// threads to probe the document's `PersistentMpc` without lock contention.
pub struct ParallelMpcSlot {
    ptr: AtomicPtr<PersistentMpc>,
}

impl Default for ParallelMpcSlot {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl ParallelMpcSlot {
    /// Creates an empty (unpopulated) `ParallelMpcSlot`.
    #[inline]
    pub const fn new() -> Self {
        Self {
            ptr: AtomicPtr::new(ptr::null_mut()),
        }
    }

    /// Sanderling: Returns whether a `PersistentMpc` is currently published for parallel
    /// traversal (indicating workers should record newly cascaded entries into `mpc_pending`).
    #[inline]
    pub fn is_active(&self) -> bool {
        !self.ptr.load(Ordering::Acquire).is_null()
    }

    /// Probes the borrowed `PersistentMpc` if one is currently published for parallel traversal.
    #[inline]
    pub fn lookup(&self, current_epoch: u64, key: &MpcKey) -> Option<Arc<ComputedValues>> {
        let ptr = self.ptr.load(Ordering::Acquire);
        if ptr.is_null() {
            return None;
        }
        // SAFETY: While non-null, `with_borrowed` guarantees `&PersistentMpc` is immutably
        // borrowed and outlives all concurrent readers.
        unsafe { (&*ptr).lookup(current_epoch, key) }
    }

    /// Publishes `mpc` for lock-free read-only lookups for the duration of `f`, clearing the
    /// slot on exit (including unwind) before returning.
    ///
    /// # Safety
    /// All threads that may call `lookup` on `self` while `mpc` is published must complete
    /// before `f` returns (guaranteed by `rayon::ThreadPool::in_place_scope_fifo`).
    pub(crate) unsafe fn with_borrowed<'a, 'b, R>(
        &'a self,
        mpc: &'b PersistentMpc,
        f: impl FnOnce() -> R,
    ) -> R {
        struct ResetGuard<'a>(&'a AtomicPtr<PersistentMpc>);
        impl Drop for ResetGuard<'_> {
            fn drop(&mut self) {
                self.0.store(ptr::null_mut(), Ordering::Release);
            }
        }
        debug_assert!(self.ptr.load(Ordering::Acquire).is_null());
        self.ptr
            .store(mpc as *const PersistentMpc as *mut PersistentMpc, Ordering::Release);
        let _guard = ResetGuard(&self.ptr);
        f()
    }
}
