/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! The style bloom filter is used as an optimization when matching deep
//! descendant selectors.

#![deny(missing_docs)]

use crate::LocalName;
use crate::dom::{SendElement, TElement};
use atomic_refcell::{AtomicRefCell, AtomicRefMut};
use selectors::bloom::BloomFilter;
use smallvec::SmallVec;

thread_local! {
    /// Bloom filters are large allocations, so we store them in thread-local storage
    /// such that they can be reused across style traversals. StyleBloom is responsible
    /// for ensuring that the bloom filter is zeroed when it is dropped.
    ///
    /// We intentionally leak this from TLS because we don't have the guarantee
    /// of TLS destructors to run in worker threads.
    ///
    /// Also, leaking it guarantees that we can borrow it indefinitely.
    ///
    /// We could change this once https://github.com/rayon-rs/rayon/issues/688
    /// is fixed, hopefully, which point we'd need to change the filter member below to be an
    /// arc and carry an owning reference around or so.
    static BLOOM_KEY: &'static AtomicRefCell<BloomFilter> = Box::leak(Default::default());
}

/// A struct that allows us to fast-reject deep descendant selectors avoiding
/// selector-matching.
///
/// This is implemented using a counting bloom filter, and it's a standard
/// optimization. See Gecko's `AncestorFilter`, and Blink's and WebKit's
/// `SelectorFilter`.
///
/// The constraints for Servo's style system are a bit different compared to
/// traditional style systems given Servo does a parallel breadth-first
/// traversal instead of a sequential depth-first traversal.
///
/// This implies that we need to track a bit more state than other browsers to
/// ensure we're doing the correct thing during the traversal, and being able to
/// apply this optimization effectively.
///
/// Concretely, we have a bloom filter instance per worker thread, and we track
/// the current DOM depth in order to find a common ancestor when it doesn't
/// match the previous element we've styled.
///
/// This is usually a pretty fast operation (we use to be one level deeper than
/// the previous one), but in the case of work-stealing, we may needed to push
/// and pop multiple elements.
///
/// See the `insert_parents_recovering`, where most of the magic happens.
///
/// Regarding thread-safety, this struct is safe because:
///
///  * We clear this after a restyle.
///  * The DOM shape and attributes (and every other thing we access here) are
///    immutable during a restyle.
///
pub struct StyleBloom<E: TElement> {
    /// A handle to the bloom filter from the thread upon which this StyleBloom
    /// was created. We use AtomicRefCell so that this is all |Send|, which allows
    /// StyleBloom to live in ThreadLocalStyleContext, which is dropped from the
    /// parent thread.
    filter: AtomicRefMut<'static, BloomFilter>,

    /// The stack of elements that this bloom filter contains, along with the
    /// starting offset in `pushed_hashes` for each element.
    /// Sanderling: Sized to 32 inline elements / 128 inline hashes so deep modern DOMs
    /// (e.g. Nuxt/Next/React trees of depth 16-32) avoid heap spills per worker thread.
    elements: SmallVec<[PushedElement<E>; 32]>,

    /// Stack of hashes that have been pushed onto this filter.
    pushed_hashes: SmallVec<[u32; 128]>,
}

/// The very rough benchmarks in the selectors crate show clear()
/// costing about 25 times more than remove_hash(). We use this to implement
/// clear() more efficiently when only a small number of hashes have been
/// pushed.
///
/// One subtly to note is that remove_hash() will not touch the value
/// if the filter overflowed. However, overflow can only occur if we
/// get 255 collisions on the same hash value, and 25 < 255.
const MEMSET_CLEAR_THRESHOLD: usize = 25;

struct PushedElement<E: TElement> {
    /// The element that was pushed.
    element: SendElement<E>,

    /// Sanderling: Starting index in `pushed_hashes` for this element's hashes, enabling
    /// single-pass batch truncation of multiple ancestors in `truncate_to`.
    pushed_hashes_start: u32,
}

impl<E: TElement> PushedElement<E> {
    #[inline]
    fn new(el: E, pushed_hashes_start: u32) -> Self {
        PushedElement {
            element: unsafe { SendElement::new(el) },
            pushed_hashes_start,
        }
    }
}

/// Returns whether the attribute name is excluded from the bloom filter.
///
/// We do this for attributes that are very common but not commonly used in
/// selectors.
#[inline]
pub fn is_attr_name_excluded_from_filter(name: &LocalName) -> bool {
    *name == local_name!("class") || *name == local_name!("id") || *name == local_name!("style")
}

/// Gather all relevant hash for fast-reject filters from an element.
#[inline]
pub fn each_relevant_element_hash<E, F>(element: E, mut f: F)
where
    E: TElement,
    F: FnMut(u32),
{
    f(element.local_name().get_hash32());
    f(element.namespace().get_hash32());

    if let Some(id) = element.id() {
        f(id.get_hash32());
    }

    element.each_class(|class| f(class.get_hash32()));

    element.each_attr_name(|name| {
        if !is_attr_name_excluded_from_filter(name) {
            f(name.get_hash32())
        }
    });
}

/// Sanderling: Variant of `each_relevant_element_hash` for the LIFO ancestor stack in
/// `StyleBloom` that skips redundant `namespace` and `local_name` hashes already guaranteed
/// present in the filter by `prev_element` (the immediate ancestor below on the stack).
#[inline]
fn each_relevant_element_hash_deduped<E, F>(element: E, prev_element: Option<E>, mut f: F)
where
    E: TElement,
    F: FnMut(u32),
{
    let local_name = element.local_name();
    if !prev_element.is_some_and(|p| p.local_name() == local_name) {
        f(local_name.get_hash32());
    }
    let namespace = element.namespace();
    if !prev_element.is_some_and(|p| p.namespace() == namespace) {
        f(namespace.get_hash32());
    }

    if let Some(id) = element.id() {
        f(id.get_hash32());
    }

    element.each_class(|class| f(class.get_hash32()));

    element.each_attr_name(|name| {
        if !is_attr_name_excluded_from_filter(name) {
            f(name.get_hash32())
        }
    });
}

impl<E: TElement> Drop for StyleBloom<E> {
    fn drop(&mut self) {
        // Leave the reusable bloom filter in a zeroed state.
        self.clear();
    }
}

impl<E: TElement> Default for StyleBloom<E> {
    fn default() -> Self {
        Self::new()
    }
}

impl<E: TElement> StyleBloom<E> {
    /// Create an empty `StyleBloom`. Because StyleBloom acquires the thread-
    /// local filter buffer, creating multiple live StyleBloom instances at
    /// the same time on the same thread will panic.

    // Forced out of line to limit stack frame sizes after extra inlining from
    // https://github.com/rust-lang/rust/pull/43931
    //
    // See https://github.com/servo/servo/pull/18420#issuecomment-328769322
    #[inline(never)]
    pub fn new() -> Self {
        let filter = BLOOM_KEY.with(|b| b.borrow_mut());
        debug_assert!(
            filter.is_zeroed(),
            "Forgot to zero the bloom filter last time"
        );
        StyleBloom {
            filter,
            elements: Default::default(),
            pushed_hashes: Default::default(),
        }
    }

    /// Return the bloom filter used properly by the `selectors` crate.
    #[inline]
    pub fn filter(&self) -> &BloomFilter {
        &self.filter
    }

    /// Push an element to the bloom filter, knowing that it's a child of the
    /// last element parent.
    #[inline]
    pub fn push(&mut self, element: E) {
        if cfg!(debug_assertions) && self.elements.is_empty() {
            assert!(element.traversal_parent().is_none());
        }
        self.push_internal(element);
    }

    /// Same as `push`, but without asserting, in order to use it from
    /// `rebuild`.
    #[inline]
    fn push_internal(&mut self, element: E) {
        let start = self.pushed_hashes.len() as u32;
        let prev = self.elements.last().map(|p| *p.element);
        each_relevant_element_hash_deduped(element, prev, |hash| {
            self.filter.insert_hash(hash);
            self.pushed_hashes.push(hash);
        });
        self.elements.push(PushedElement::new(element, start));
    }

    /// Sanderling: Removes all elements from `target_elements_len..` in a single slice pass
    /// over `pushed_hashes` (or a single `filter.clear()` when emptying `> MEMSET_CLEAR_THRESHOLD`
    /// hashes), avoiding per-element `pop()` and per-hash `SmallVec::pop()` overhead.
    #[inline]
    fn truncate_to(&mut self, target_elements_len: usize) {
        debug_assert!(target_elements_len < self.elements.len());
        let target_hash_len = self.elements[target_elements_len].pushed_hashes_start as usize;

        if cfg!(debug_assertions) {
            let mut end = self.pushed_hashes.len();
            for idx in (target_elements_len..self.elements.len()).rev() {
                let pushed = &self.elements[idx];
                let start = pushed.pushed_hashes_start as usize;
                let prev = if idx > 0 {
                    Some(*self.elements[idx - 1].element)
                } else {
                    None
                };
                let mut expected_hashes = Vec::new();
                each_relevant_element_hash_deduped(*pushed.element, prev, |hash| {
                    expected_hashes.push(hash);
                });
                debug_assert_eq!(&self.pushed_hashes[start..end], &expected_hashes[..]);
                end = start;
            }
            debug_assert_eq!(end, target_hash_len);
        }

        if target_elements_len == 0 && self.pushed_hashes.len() > MEMSET_CLEAR_THRESHOLD {
            self.filter.clear();
        } else {
            for &hash in &self.pushed_hashes[target_hash_len..] {
                self.filter.remove_hash(hash);
            }
        }
        self.pushed_hashes.truncate(target_hash_len);
        self.elements.truncate(target_elements_len);
    }

    /// Returns the DOM depth of elements that can be correctly
    /// matched against the bloom filter (that is, the number of
    /// elements in our list).
    #[inline]
    pub fn matching_depth(&self) -> usize {
        self.elements.len()
    }

    /// Clears the bloom filter.
    pub fn clear(&mut self) {
        self.elements.clear();

        if self.pushed_hashes.len() > MEMSET_CLEAR_THRESHOLD {
            self.filter.clear();
            self.pushed_hashes.clear();
        } else {
            for &hash in &self.pushed_hashes {
                self.filter.remove_hash(hash);
            }
            self.pushed_hashes.clear();
            debug_assert!(self.filter.is_zeroed());
        }
    }

    /// Rebuilds the bloom filter up to the parent of the given element.
    pub fn rebuild(&mut self, mut element: E) {
        self.clear();

        let mut parents_to_insert = SmallVec::<[E; 32]>::new();
        while let Some(parent) = element.traversal_parent() {
            parents_to_insert.push(parent);
            element = parent;
        }

        for parent in parents_to_insert.drain(..).rev() {
            self.push(parent);
        }
    }

    /// In debug builds, asserts that all the parents of `element` are in the
    /// bloom filter.
    ///
    /// Goes away in release builds.
    pub fn assert_complete(&self, mut element: E) {
        if cfg!(debug_assertions) {
            let mut checked = 0;
            while let Some(parent) = element.traversal_parent() {
                assert_eq!(
                    parent,
                    *(self.elements[self.elements.len() - 1 - checked].element)
                );
                element = parent;
                checked += 1;
            }
            assert_eq!(checked, self.elements.len());
        }
    }

    /// Get the element that represents the chain of things inserted
    /// into the filter right now.  That chain is the given element
    /// (if any) and its ancestors.
    #[inline]
    pub fn current_parent(&self) -> Option<E> {
        self.elements.last().map(|el| *el.element)
    }

    /// Insert the parents of an element in the bloom filter, trying to recover
    /// the filter if the last element inserted doesn't match.
    ///
    /// Gets the element depth in the dom, to make it efficient, or if not
    /// provided always rebuilds the filter from scratch.
    ///
    /// Returns the new bloom filter depth, that the traversal code is
    /// responsible to keep around if it wants to get an effective filter.
    pub fn insert_parents_recovering(&mut self, element: E, element_depth: usize) {
        // Easy case, we're in a different restyle, or we're empty.
        if self.elements.is_empty() {
            self.rebuild(element);
            return;
        }

        let traversal_parent = match element.traversal_parent() {
            Some(parent) => parent,
            None => {
                // Yay, another easy case.
                self.clear();
                return;
            },
        };

        if self.current_parent() == Some(traversal_parent) {
            // Ta da, cache hit, we're all done.
            return;
        }

        if element_depth == 0 {
            self.clear();
            return;
        }

        // We should've early exited above.
        debug_assert!(
            element_depth != 0,
            "We should have already cleared the bloom filter"
        );
        debug_assert!(!self.elements.is_empty(), "How! We should've just rebuilt!");

        let cur_len = self.elements.len();
        // Sanderling: Fast-path descending one level deeper (parent -> first child) without
        // allocating `parents_to_insert` or running the common-ancestor walk.
        if element_depth == cur_len + 1
            && traversal_parent.traversal_parent() == Some(*self.elements[cur_len - 1].element)
        {
            self.push_internal(traversal_parent);
            debug_assert_eq!(self.elements.len(), element_depth);
            return;
        }

        // Sanderling: Fast-path advancing to a sibling parent's children at the same BFS depth
        // (cousin transition — the most frequent non-sibling case in BFS traversal).
        if element_depth == cur_len
            && cur_len >= 2
            && traversal_parent.traversal_parent() == Some(*self.elements[cur_len - 2].element)
        {
            self.truncate_to(cur_len - 1);
            self.push_internal(traversal_parent);
            debug_assert_eq!(self.elements.len(), element_depth);
            return;
        }

        // Now the fun begins: We have the depth of the dom and the depth of the
        // last element inserted in the filter, let's try to find a common
        // parent without mutating the filter until we know the exact truncation point.
        let mut target_len = cur_len.min(element_depth);

        // Now let's try to find a common parent in the bloom filter chain,
        // starting with traversal_parent.
        let mut common_parent = traversal_parent;
        let mut common_parent_depth = element_depth - 1;

        // Let's collect the parents we are going to need to insert once we've
        // found the common one.
        let mut parents_to_insert = SmallVec::<[E; 32]>::new();

        // If the bloom filter still doesn't have enough elements, the common
        // parent is up in the dom.
        while common_parent_depth > target_len - 1 {
            parents_to_insert.push(common_parent);
            common_parent = common_parent.traversal_parent().expect("We were lied to");
            common_parent_depth -= 1;
        }

        // Now the two depths are the same.
        debug_assert_eq!(common_parent_depth, target_len - 1);

        // Happy case: The parents match, we only need to push the ancestors
        // we've collected and we'll never enter in this loop.
        //
        // Not-so-happy case: Parent's don't match, so we need to keep going up
        // until we find a common ancestor.
        //
        // Gecko currently models native anonymous content that conceptually
        // hangs off the document (such as scrollbars) as a separate subtree
        // from the document root.
        //
        // Thus it's possible with Gecko that we do not find any common
        // ancestor.
        while *(self.elements[target_len - 1].element) != common_parent {
            parents_to_insert.push(common_parent);
            target_len -= 1;
            common_parent = match common_parent.traversal_parent() {
                Some(parent) => {
                    debug_assert!(target_len > 0);
                    parent
                },
                None => {
                    debug_assert_eq!(target_len, 0);
                    if cfg!(feature = "gecko") {
                        break;
                    } else {
                        panic!("should have found a common ancestor");
                    }
                },
            };
        }

        if target_len < self.elements.len() {
            self.truncate_to(target_len);
        }

        // Now the parents match, so insert the stack of elements we have been
        // collecting so far.
        for parent in parents_to_insert.drain(..).rev() {
            self.push(parent);
        }

        debug_assert_eq!(self.elements.len(), element_depth);

        // We're done! Easy.
    }
}

pub(crate) trait AtomExt {
    fn get_hash32(&self) -> u32;
}

#[cfg(feature = "servo")]
impl<Static: string_cache::StaticAtomSet> AtomExt for string_cache::Atom<Static> {
    #[inline]
    fn get_hash32(&self) -> u32 {
        // Sanderling: mix folded 32-bit atom hash so short inline Atoms (<= 7 bytes) distribute
        // uniformly across BloomFilter slots and subtree_filter bit positions. Must stay
        // identical to `collect_selector_hashes` in `selectors/parser.rs` and
        // `subtree_filter_bits` in `servo-script/dom/element/element.rs`.
        let hash64 = self.get_hash();
        let h = ((hash64 >> 32) as u32 ^ (hash64 as u32)).wrapping_mul(0x9e37_79b9);
        h ^ (h >> 16)
    }
}

#[cfg(feature = "gecko")]
impl AtomExt for crate::Atom {
    #[inline]
    fn get_hash32(&self) -> u32 {
        self.get_hash()
    }
}

#[cfg(feature = "gecko")]
impl AtomExt for crate::WeakAtom {
    #[inline]
    fn get_hash32(&self) -> u32 {
        self.get_hash()
    }
}
