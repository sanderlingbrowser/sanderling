/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Traversing the DOM tree; the bloom filter.

use crate::computed_value_flags::ComputedValueFlags;
use crate::context::{
    ElementCascadeInputs, QuirksMode, SequentialStyleScratch, SharedStyleContext, StyleContext,
    ThreadLocalStyleContext,
};
use crate::data::{EagerPseudoStyles, ElementData, ElementStyles, RestyleKind};
use crate::dom::{OpaqueNode, TElement, TNode};
use crate::invalidation::element::restyle_hints::RestyleHint;
use crate::matching::MatchMethods;
use crate::selector_parser::PseudoElement;
use crate::sharing::StyleSharingTarget;
use crate::style_resolver::{
    PrimaryStyle, PseudoElementResolution, ResolvedElementStyles, ResolvedStyle,
    StyleResolverForElement,
};
use crate::stylist::RuleInclusion;
use crate::traversal_flags::TraversalFlags;
use hashbrown::HashMap;
use selectors::matching::SelectorCaches;
#[cfg(feature = "gecko")]
use selectors::parser::PseudoElement as PseudoElementTrait;
use smallvec::SmallVec;

/// A cache from element reference to known-valid computed style.
pub type UndisplayedStyleCache =
    HashMap<selectors::OpaqueElement, servo_arc::Arc<crate::properties::ComputedValues>>;

/// We use this structure, rather than just returning a boolean from pre_traverse,
/// to enforce that callers process root invalidations before starting the traversal.
pub struct PreTraverseToken<E: TElement>(Option<E>);
impl<E: TElement> PreTraverseToken<E> {
    /// Whether we should traverse children.
    pub fn should_traverse(&self) -> bool {
        self.0.is_some()
    }

    /// Returns the traversal root for the current traversal.
    pub(crate) fn traversal_root(self) -> Option<E> {
        self.0
    }
}

/// A DOM Traversal trait, that is used to generically implement styling for
/// Gecko and Servo.
pub trait DomTraversal<E: TElement>: Sync {
    /// Process `node` on the way down, before its children have been processed.
    ///
    /// The callback is invoked for each child node that should be processed by
    /// the traversal.
    fn process_preorder<F>(
        &self,
        context: &mut StyleContext<E>,
        node: E::ConcreteNode,
        note_child: F,
    ) where
        F: FnMut(E::ConcreteNode);

    /// Process `node` on the way up, after its children have been processed.
    ///
    /// This is only executed if `needs_postorder_traversal` returns true.
    fn process_postorder(&self, contect: &mut StyleContext<E>, node: E::ConcreteNode);

    /// Sanderling: whether the children of an element whose style was computed just now are left out
    /// of this traversal.
    fn leaves_out_children(&self, _element: E, _data: &ElementData) -> bool {
        false
    }

    /// Boolean that specifies whether a bottom up traversal should be
    /// performed.
    ///
    /// If it's false, then process_postorder has no effect at all.
    fn needs_postorder_traversal() -> bool {
        true
    }

    /// Handles the postorder step of the traversal, if it exists, by bubbling
    /// up the parent chain.
    ///
    /// If we are the last child that finished processing, recursively process
    /// our parent. Else, stop. Also, stop at the root.
    ///
    /// Thus, if we start with all the leaves of a tree, we end up traversing
    /// the whole tree bottom-up because each parent will be processed exactly
    /// once (by the last child that finishes processing).
    ///
    /// The only communication between siblings is that they both
    /// fetch-and-subtract the parent's children count. This makes it safe to
    /// call durign the parallel traversal.
    fn handle_postorder_traversal(
        &self,
        context: &mut StyleContext<E>,
        root: OpaqueNode,
        mut node: E::ConcreteNode,
        children_to_process: isize,
    ) {
        // If the postorder step is a no-op, don't bother.
        if !Self::needs_postorder_traversal() {
            return;
        }

        if children_to_process == 0 {
            // We are a leaf. Walk up the chain.
            loop {
                self.process_postorder(context, node);
                if node.opaque() == root {
                    break;
                }
                let parent = node.traversal_parent().unwrap();
                let remaining = parent.did_process_child();
                if remaining != 0 {
                    // The parent has other unprocessed descendants. We only
                    // perform postorder processing after the last descendant
                    // has been processed.
                    break;
                }

                node = parent.as_node();
            }
        } else {
            // Otherwise record the number of children to process when the time
            // comes.
            node.as_element()
                .unwrap()
                .store_children_to_process(children_to_process);
        }
    }

    /// Style invalidations happen when traversing from a parent to its children.
    /// However, this mechanism can't handle style invalidations on the root. As
    /// such, we have a pre-traversal step to handle that part and determine whether
    /// a full traversal is needed.
    fn pre_traverse(root: E, shared_context: &SharedStyleContext) -> PreTraverseToken<E> {
        use crate::invalidation::element::state_and_attributes::propagate_dirty_bit_up_to;

        let traversal_flags = shared_context.traversal_flags;

        let mut data = root.mutate_data();
        let mut data = data.as_deref_mut();

        if let Some(ref mut data) = data
            && !traversal_flags.for_animation_only()
        {
            // Invalidate our style, and that of our siblings and
            // descendants as needed.
            let invalidation_result = data.invalidate_style_if_needed(
                root,
                shared_context,
                None,
                &mut SelectorCaches::default(),
            );

            if invalidation_result.has_invalidated_siblings() {
                let actual_root = root.as_node().parent_element_or_host().expect(
                    "How in the world can you invalidate \
                         siblings without a parent?",
                );
                propagate_dirty_bit_up_to(actual_root, root);
                return PreTraverseToken(Some(actual_root));
            }
        }

        let should_traverse =
            Self::element_needs_traversal(root, traversal_flags, data.as_mut().map(|d| &**d));

        // If we're not going to traverse at all, we may need to clear some state
        // off the root (which would normally be done at the end of recalc_style_at).
        if !should_traverse && data.is_some() {
            clear_state_after_traversing(root, data.unwrap(), traversal_flags);
        }

        PreTraverseToken(if should_traverse { Some(root) } else { None })
    }

    /// Returns true if traversal is needed for the given element and subtree.
    fn element_needs_traversal(
        el: E,
        traversal_flags: TraversalFlags,
        data: Option<&ElementData>,
    ) -> bool {
        debug!(
            "element_needs_traversal({:?}, {:?}, {:?})",
            el, traversal_flags, data
        );

        // Unwrap the data.
        let data = match data {
            Some(d) if d.has_styles() => d,
            _ => return true,
        };

        if traversal_flags.for_animation_only() {
            // In case of animation-only traversal we need to traverse the element if the element
            // has animation only dirty descendants bit, or animation-only restyle hint.
            return el.has_animation_only_dirty_descendants()
                || data.hint.has_animation_hint_or_recascade();
        }

        // If the dirty descendants bit is set, we need to traverse no matter
        // what. Skip examining the ElementData.
        if el.has_dirty_descendants() {
            return true;
        }

        // If we have a restyle hint or need to recascade, we need to visit the
        // element.
        //
        // Note that this is different than checking has_current_styles_for_traversal(),
        // since that can return true even if we have a restyle hint indicating
        // that the element's descendants (but not necessarily the element) need
        // restyling.
        if !data.hint.is_empty() {
            return true;
        }

        // Servo uses the post-order traversal for flow construction, so we need
        // to traverse any element with damage so that we can perform fixup /
        // reconstruction on our way back up the tree.
        if cfg!(feature = "servo") && !data.damage.is_empty() {
            return true;
        }

        trace!("{:?} doesn't need traversal", el);
        false
    }

    /// Return the shared style context common to all worker threads.
    fn shared_context(&self) -> &SharedStyleContext<'_>;
}

/// Manually resolve style by sequentially walking up the parent chain to the
/// first styled Element, ignoring pending restyles. The resolved style is made
/// available via a callback, and can be dropped by the time this function
/// returns in the display:none subtree case.
pub fn resolve_style<E>(
    context: &mut StyleContext<E>,
    element: E,
    rule_inclusion: RuleInclusion,
    pseudo: Option<&PseudoElement>,
    mut undisplayed_style_cache: Option<&mut UndisplayedStyleCache>,
) -> ElementStyles
where
    E: TElement,
{
    debug_assert!(
        rule_inclusion == RuleInclusion::DefaultOnly
            || pseudo.is_some_and(|p| p.is_before_or_after())
            || element.borrow_data().is_none_or(|d| !d.has_styles()),
        "Why are we here?"
    );
    debug_assert!(
        rule_inclusion == RuleInclusion::All || undisplayed_style_cache.is_none(),
        "can't use the cache for default styles only"
    );

    let mut ancestors_requiring_style_resolution = SmallVec::<[E; 16]>::new();

    // Clear the bloom filter, just in case the caller is reusing TLS.
    context.thread_local.bloom_filter.clear();

    let mut style = None;
    let mut ancestor = element.traversal_parent();
    while let Some(current) = ancestor {
        if rule_inclusion == RuleInclusion::All
            && let Some(data) = current.borrow_data()
            && let Some(ancestor_style) = data.styles.get_primary()
        {
            style = Some(ancestor_style.clone());
            break;
        }
        if let Some(ref mut cache) = undisplayed_style_cache
            && let Some(s) = cache.get(&current.opaque())
        {
            style = Some(s.clone());
            break;
        }
        ancestors_requiring_style_resolution.push(current);
        ancestor = current.traversal_parent();
    }

    if let Some(ancestor) = ancestor {
        context.thread_local.bloom_filter.rebuild(ancestor);
        context.thread_local.bloom_filter.push(ancestor);
    }

    let mut layout_parent_style = style.clone();
    while let Some(style) = layout_parent_style.take() {
        if !style.is_display_contents() {
            layout_parent_style = Some(style);
            break;
        }

        ancestor = ancestor.unwrap().traversal_parent();
        layout_parent_style =
            ancestor.and_then(|a| a.borrow_data().map(|data| data.styles.primary().clone()));
    }

    for ancestor in ancestors_requiring_style_resolution.iter().rev() {
        context.thread_local.bloom_filter.assert_complete(*ancestor);
        context.thread_local.current_dom_depth = context.thread_local.bloom_filter.matching_depth();

        // Actually `PseudoElementResolution` doesn't really matter here.
        // (but it does matter below!).
        let primary_style = StyleResolverForElement::new(
            *ancestor,
            context,
            rule_inclusion,
            PseudoElementResolution::IfApplicable,
        )
        .resolve_primary_style(style.as_deref(), layout_parent_style.as_deref());

        let is_display_contents = primary_style.style().is_display_contents();

        style = Some(primary_style.style.0);
        if !is_display_contents {
            layout_parent_style = style.clone();
        }

        if let Some(ref mut cache) = undisplayed_style_cache {
            cache.insert(ancestor.opaque(), style.clone().unwrap());
        }
        context.thread_local.bloom_filter.push(*ancestor);
    }

    context.thread_local.bloom_filter.assert_complete(element);
    context.thread_local.current_dom_depth = context.thread_local.bloom_filter.matching_depth();
    let styles: ElementStyles = StyleResolverForElement::new(
        element,
        context,
        rule_inclusion,
        PseudoElementResolution::Force,
    )
    .resolve_style(style.as_deref(), layout_parent_style.as_deref())
    .into();

    if let Some(ref mut cache) = undisplayed_style_cache {
        cache.insert(element.opaque(), styles.primary().clone());
    }

    styles
}

/// Calculates the style for a single node.
#[inline]
#[allow(unsafe_code)]
pub fn recalc_style_at<E, D, F>(
    traversal: &D,
    context: &mut StyleContext<E>,
    element: E,
    data: &mut ElementData,
    note_child: F,
) where
    E: TElement,
    D: DomTraversal<E>,
    F: FnMut(E::ConcreteNode),
{
    let flags = context.shared.traversal_flags;
    let is_initial_style = !data.has_styles();

    context.thread_local.statistics.elements_traversed += 1;
    debug_assert!(
        flags.intersects(TraversalFlags::AnimationOnly)
            || is_initial_style
            || !element.has_snapshot()
            || element.handled_snapshot(),
        "Should've handled snapshots here already"
    );

    let restyle_kind = data.restyle_kind(context.shared);
    debug!(
        "recalc_style_at: {:?} (restyle_kind={:?}, dirty_descendants={:?}, data={:?})",
        element,
        restyle_kind,
        element.has_dirty_descendants(),
        data
    );

    let mut child_restyle_hint = RestyleHint::empty();

    // Compute style for this element if necessary.
    if let Some(restyle_kind) = restyle_kind {
        child_restyle_hint = compute_style(context, element, data, restyle_kind);

        if !element.matches_user_and_content_rules() {
            // We must always cascade native anonymous subtrees, since they
            // may have pseudo-elements underneath that would inherit from the
            // closest non-NAC ancestor instead of us.
            child_restyle_hint |= RestyleHint::RECASCADE_SELF;
        }

        // If we're restyling this element to display:none, throw away all style
        // data in the subtree, notify the caller to early-return.
        if data.styles.is_display_none() {
            debug!(
                "{:?} style is display:none - clearing data from descendants.",
                element
            );
            unsafe {
                clear_descendant_data(element);
            }
        }

        // Inform any paint worklets of changed style, to speculatively
        // evaluate the worklet code. In the case that the size hasn't changed,
        // this will result in increased concurrency between script and layout.
        notify_paint_worklet(context, data);
    } else {
        debug_assert!(data.has_styles());
        data.set_traversed_without_styling();
    }

    // Now that matching and cascading is done, clear the bits corresponding to
    // those operations and compute the propagated restyle hint (unless we're
    // not processing invalidations, in which case don't need to propagate it
    // and must avoid clearing it).
    debug_assert!(
        flags.for_animation_only() || !data.hint.has_animation_hint(),
        "animation restyle hint should be handled during \
         animation-only restyles"
    );
    let mut propagated_hint = data.hint.propagate(&flags);
    trace!(
        "propagated_hint={:?}, restyle_requirement={:?}, \
         is_display_none={:?}, implementing_pseudo={:?}",
        propagated_hint,
        child_restyle_hint,
        data.styles.is_display_none(),
        element.implemented_pseudo_element()
    );

    // Integrate the child cascade requirement into the propagated hint.
    propagated_hint |= child_restyle_hint;

    let has_dirty_descendants_for_this_restyle = if flags.for_animation_only() {
        element.has_animation_only_dirty_descendants()
    } else {
        element.has_dirty_descendants()
    };

    // Before examining each child individually, try to prove that our children
    // don't need style processing. They need processing if any of the following
    // conditions hold:
    //
    //  * We have the dirty descendants bit.
    //  * We're propagating a restyle hint.
    //  * This is a servo non-incremental traversal.
    //
    // We only do this if we're not a display: none root, since in that case
    // it's useless to style children.
    let mut traverse_children =
        has_dirty_descendants_for_this_restyle || !propagated_hint.is_empty();

    traverse_children = traverse_children
        && !data.styles.is_display_none()
        && !traversal.leaves_out_children(element, data);

    // Examine our children, and enqueue the appropriate ones for traversal.
    if traverse_children {
        note_children::<E, D, F>(
            context,
            element,
            propagated_hint,
            is_initial_style,
            note_child,
        );
    }

    // FIXME(bholley): Make these assertions pass for servo.
    if cfg!(feature = "gecko") && cfg!(debug_assertions) && data.styles.is_display_none() {
        debug_assert!(!element.has_dirty_descendants());
        debug_assert!(!element.has_animation_only_dirty_descendants());
    }

    clear_state_after_traversing(element, data, flags);
}

fn clear_state_after_traversing<E>(element: E, data: &mut ElementData, flags: TraversalFlags)
where
    E: TElement,
{
    if flags.intersects(TraversalFlags::FinalAnimationTraversal) {
        debug_assert!(flags.for_animation_only());
        data.clear_restyle_flags_and_damage();
        unsafe {
            element.unset_animation_only_dirty_descendants();
        }
    }
}

fn compute_style<E>(
    context: &mut StyleContext<E>,
    element: E,
    data: &mut ElementData,
    kind: RestyleKind,
) -> RestyleHint
where
    E: TElement,
{
    use crate::data::RestyleKind::*;

    context.thread_local.statistics.elements_styled += 1;
    debug!("compute_style: {:?} (kind={:?})", element, kind);

    if data.has_styles() {
        data.set_restyled();
    }

    let mut important_rules_changed = false;
    let new_styles = match kind {
        MatchAndCascade => {
            debug_assert!(
                !context.shared.traversal_flags.for_animation_only() || !data.has_styles(),
                "MatchAndCascade shouldn't normally be processed during animation-only traversal"
            );
            // Ensure the bloom filter is up to date.
            context
                .thread_local
                .bloom_filter
                .insert_parents_recovering(element, context.thread_local.current_dom_depth);

            context.thread_local.bloom_filter.assert_complete(element);
            debug_assert_eq!(
                context.thread_local.bloom_filter.matching_depth(),
                context.thread_local.current_dom_depth
            );

            // This is only relevant for animations as of right now.
            important_rules_changed = true;

            let mut target = StyleSharingTarget::new(element);

            // Now that our bloom filter is set up, try the style sharing
            // cache.
            match target.share_style_if_possible(context) {
                Some(shared_styles) => {
                    context.thread_local.statistics.styles_shared += 1;
                    shared_styles
                },
                None => {
                    context.thread_local.statistics.elements_matched += 1;
                    // Perform the matching and cascading.
                    let new_styles = {
                        let mut resolver = StyleResolverForElement::new(
                            element,
                            context,
                            RuleInclusion::All,
                            PseudoElementResolution::IfApplicable,
                        );

                        resolver.resolve_style_with_default_parents()
                    };

                    let dom_depth = context.thread_local.current_dom_depth;
                    context.thread_local.sharing_cache.insert_if_possible(
                        &element,
                        &new_styles.primary,
                        Some(&mut target),
                        dom_depth,
                        context.shared,
                    );

                    new_styles
                },
            }
        },
        CascadeWithReplacements(flags) => {
            // Skipping full matching, load cascade inputs from previous values.
            let mut cascade_inputs = ElementCascadeInputs::new_from_element_data(data);
            important_rules_changed = element.replace_rules(flags, context, &mut cascade_inputs);

            // Sanderling: Try inline-style CoW delta cascade when the element's ONLY pending
            // hint is `RESTYLE_STYLE_ATTRIBUTE` (guaranteeing its parent style is unchanged)
            // and it has no eager pseudo-elements.
            if data.hint.bits() == RestyleHint::RESTYLE_STYLE_ATTRIBUTE.bits()
                && data.styles.pseudos.is_empty()
                && !context
                    .shared
                    .traversal_flags
                    .contains(TraversalFlags::ForCSSRuleChanges)
                && !context.shared.traversal_flags.for_animation_only()
                && let Some(old_primary) = data.styles.primary.as_deref()
                && let Some(delta_style) = crate::style_resolver::try_delta_cascade_primary(
                    element,
                    context,
                    old_primary,
                    &cascade_inputs.primary,
                )
            {
                ResolvedElementStyles {
                    primary: PrimaryStyle {
                        style: ResolvedStyle(delta_style),
                        reused_via_rule_node: false,
                    },
                    pseudos: EagerPseudoStyles::default(),
                }
            } else {
                let mut resolver = StyleResolverForElement::new(
                    element,
                    context,
                    RuleInclusion::All,
                    PseudoElementResolution::IfApplicable,
                );

                resolver.cascade_styles_with_default_parents(cascade_inputs)
            }
        },
        CascadeOnly => {
            // Skipping full matching, load cascade inputs from previous values.
            let cascade_inputs = ElementCascadeInputs::new_from_element_data(data);

            let new_styles = {
                let mut resolver = StyleResolverForElement::new(
                    element,
                    context,
                    RuleInclusion::All,
                    PseudoElementResolution::IfApplicable,
                );

                resolver.cascade_styles_with_default_parents(cascade_inputs)
            };

            // Insert into the cache, but only if this style isn't reused from a
            // sibling or cousin. Otherwise, recascading a bunch of identical
            // elements would unnecessarily flood the cache with identical entries.
            //
            // This is analogous to the obvious "don't insert an element that just
            // got a hit in the style sharing cache" behavior in the MatchAndCascade
            // handling above.
            //
            // Note that, for the MatchAndCascade path, we still insert elements that
            // shared styles via the rule node, because we know that there's something
            // different about them that caused them to miss the sharing cache before
            // selector matching. If we didn't, we would still end up with the same
            // number of eventual styles, but would potentially miss out on various
            // opportunities for skipping selector matching, which could hurt
            // performance.
            if !new_styles.primary.reused_via_rule_node {
                context.thread_local.sharing_cache.insert_if_possible(
                    &element,
                    &new_styles.primary,
                    None,
                    context.thread_local.current_dom_depth,
                    context.shared,
                );
            }

            new_styles
        },
    };

    // Sanderling: Detect mutations to Device root font-relative metrics or quirks-mode
    // body text color inside `finish_restyle` and immediately bump `style_cache_epoch`
    // + clear persistent caches so subsequent nodes never observe stale cached values.
    let had_styles = data.has_styles();
    let is_root = element.is_root();
    let is_quirks_body = context.shared.stylist.quirks_mode() == QuirksMode::Quirks
        && element.is_html_document_body_element();
    let old_body_color = if is_quirks_body {
        data.styles
            .primary
            .as_ref()
            .map(|s| *s.get_inherited_text().get_color())
    } else {
        None
    };

    let child_restyle_hint =
        element.finish_restyle(context, data, new_styles, important_rules_changed);

    let invalidate_device_caches = (is_root
        && (!had_styles
            || child_restyle_hint
                .contains(RestyleHint::RESTYLE_IF_AFFECTED_BY_WM_OR_ANCESTOR_FONT)))
        || (is_quirks_body
            && data
                .styles
                .primary
                .as_ref()
                .map(|s| *s.get_inherited_text().get_color())
                != old_body_color);
    if invalidate_device_caches {
        let new_epoch = context.shared.stylist.bump_style_cache_epoch();
        context.thread_local.rule_cache.sync_epoch(new_epoch);
        if let Some(ref mut mpc) = context.thread_local.mpc {
            mpc.sync_epoch(new_epoch);
        }
    }

    child_restyle_hint
}

/// Sanderling: Outcome of [`restyle_single_style_attribute_element`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SingleElementRestyleResult {
    /// Styling completed on the single element; no children require traversal.
    Done,
    /// The element has been restyled and affected direct children have been marked;
    /// the caller must fall back to `driver::traverse_dom_with_scratch` for children.
    NeedsChildTraversal,
}

/// Sanderling: Single-element inline-style restyle fast path.
///
/// Restyles a single already-styled element whose only pending hint is
/// `RestyleHint::RESTYLE_STYLE_ATTRIBUTE` (no snapshots, no dirty descendants, no eager
/// pseudo-elements, non-root), reusing `scratch`'s persistent `RuleCache` and `PersistentMpc`
/// while bypassing `pre_traverse`, `driver::traverse_dom`, `VecDeque`, and O(depth) ancestor
/// walks.
#[allow(unsafe_code)]
pub fn restyle_single_style_attribute_element<E, D>(
    traversal: &D,
    element: E,
    data: &mut ElementData,
    scratch: &mut SequentialStyleScratch,
) -> SingleElementRestyleResult
where
    E: TElement,
    D: DomTraversal<E>,
{
    let shared = traversal.shared_context();
    let flags = shared.traversal_flags;
    debug_assert!(data.has_styles());
    debug_assert_eq!(data.hint.bits(), RestyleHint::RESTYLE_STYLE_ATTRIBUTE.bits());
    debug_assert!(data.styles.pseudos.is_empty());
    debug_assert!(!element.is_root());
    debug_assert!(!element.has_dirty_descendants());
    debug_assert!(!element.has_snapshot());
    debug_assert!(element.matches_user_and_content_rules());
    debug_assert!(!flags.for_animation_only());

    scratch.sync_epoch(shared.stylist.style_cache_epoch());

    struct ScratchGuard<'a, E: TElement> {
        tlc: ThreadLocalStyleContext<E>,
        scratch: &'a mut SequentialStyleScratch,
    }
    impl<E: TElement> Drop for ScratchGuard<'_, E> {
        fn drop(&mut self) {
            self.tlc.restore_into_scratch(self.scratch);
        }
    }

    let tlc = ThreadLocalStyleContext::with_scratch(scratch);
    let mut guard = ScratchGuard { tlc, scratch };
    // Avoid the O(depth) ancestor walk in release builds because neither StyleBloom nor
    // StyleSharingCache is populated on this single-element path.
    if cfg!(debug_assertions) {
        guard.tlc.current_dom_depth = element.as_node().depth();
    }

    let child_restyle_hint = {
        let mut context = StyleContext {
            shared,
            thread_local: &mut guard.tlc,
        };
        context.thread_local.statistics.elements_traversed += 1;

        let child_hint = compute_style(
            &mut context,
            element,
            data,
            RestyleKind::CascadeWithReplacements(RestyleHint::RESTYLE_STYLE_ATTRIBUTE),
        );

        if data.styles.is_display_none() {
            unsafe {
                clear_descendant_data(element);
            }
        }

        notify_paint_worklet(&context, data);
        child_hint
    };

    let propagated_hint = data.hint.propagate(&flags) | child_restyle_hint;
    clear_state_after_traversing(element, data, flags);

    if propagated_hint.is_empty()
        || data.styles.is_display_none()
        || traversal.leaves_out_children(element, data)
    {
        return SingleElementRestyleResult::Done;
    }

    // Sanderling: For reset-only changes (e.g. transform, opacity, width, height, left, top,
    // background-color), children only need recascading if a direct child explicitly inherits
    // a reset property or is unstyled/dirty. Check in-place without enqueueing a traversal
    // when no child needs work.
    if propagated_hint.bits() == RestyleHint::RECASCADE_SELF_IF_INHERIT_RESET_STYLE.bits() {
        let mut any_child_needs_work = false;
        for child_node in element.traversal_children() {
            let Some(child) = child_node.as_element() else {
                continue;
            };
            let child_needs_work = match child.borrow_data() {
                Some(child_data) if child_data.has_styles() => {
                    child_data
                        .styles
                        .primary()
                        .flags
                        .contains(ComputedValueFlags::INHERITS_RESET_STYLE)
                        || child.has_dirty_descendants()
                        || !child_data.hint.is_empty()
                        || !child_data.damage.is_empty()
                },
                _ => true,
            };
            if child_needs_work {
                any_child_needs_work = true;
                break;
            }
        }
        if !any_child_needs_work {
            return SingleElementRestyleResult::Done;
        }
    }

    // Propagate `propagated_hint` to direct element children and mark `element` as having
    // dirty descendants so `traverse_dom_with_scratch` visits only affected children without
    // re-styling `element` itself (`data.hint` is now empty).
    let mut any_child_needs_traversal = false;
    for child_node in element.traversal_children() {
        let Some(child) = child_node.as_element() else {
            continue;
        };
        let mut child_data = child.mutate_data();
        let child_data = child_data.as_deref_mut();
        if let Some(child_data) = child_data {
            child_data.hint.insert(propagated_hint);
            if D::element_needs_traversal(child, flags, Some(&*child_data)) {
                any_child_needs_traversal = true;
            }
        } else if D::element_needs_traversal(child, flags, None) {
            any_child_needs_traversal = true;
        }
    }

    if any_child_needs_traversal {
        unsafe {
            element.set_dirty_descendants();
        }
        SingleElementRestyleResult::NeedsChildTraversal
    } else {
        SingleElementRestyleResult::Done
    }
}

#[cfg(feature = "servo")]
fn notify_paint_worklet<E>(context: &StyleContext<E>, data: &ElementData)
where
    E: TElement,
{
    use crate::values::generics::image::Image;
    use style_traits::ToCss;

    // Sanderling: Skip touching the Background struct completely when no CSS Paint
    // Worklets are registered (true on virtually all pages and Speedometer).
    if context.shared.registered_speculative_painters.is_empty() {
        return;
    }

    // We speculatively evaluate any paint worklets during styling.
    // This allows us to run paint worklets in parallel with style and layout.
    // Note that this is wasted effort if the size of the node has
    // changed, but in may cases it won't have.
    if let Some(ref values) = data.styles.primary {
        // Sanderling: Elements sharing the default Background struct cannot have a
        // PaintWorklet background-image; skip scanning the background_image list.
        let background = values.get_background();
        if std::ptr::eq(
            background,
            context
                .shared
                .stylist
                .device()
                .default_computed_values()
                .get_background(),
        ) {
            return;
        }
        for image in &background.background_image.0 {
            let (name, arguments) = match *image {
                Image::PaintWorklet(ref worklet) => (&worklet.name, &worklet.arguments),
                _ => continue,
            };
            let painter = match context.shared.registered_speculative_painters.get(name) {
                Some(painter) => painter,
                None => continue,
            };
            let properties = painter
                .properties()
                .iter()
                .filter_map(|(name, id)| id.as_shorthand().err().map(|id| (name, id)))
                .map(|(name, id)| (name.clone(), values.computed_value_to_string(id)))
                .collect();
            let arguments = arguments
                .iter()
                .map(|argument| argument.to_css_string())
                .collect();
            debug!("Notifying paint worklet {}.", painter.name());
            painter.speculatively_draw_a_paint_image(properties, arguments);
        }
    }
}

#[cfg(not(feature = "servo"))]
fn notify_paint_worklet<E>(_context: &StyleContext<E>, _data: &ElementData)
where
    E: TElement,
{
    // The CSS paint API is Servo-only at the moment
}

fn note_children<E, D, F>(
    context: &mut StyleContext<E>,
    element: E,
    propagated_hint: RestyleHint,
    is_initial_style: bool,
    mut note_child: F,
) where
    E: TElement,
    D: DomTraversal<E>,
    F: FnMut(E::ConcreteNode),
{
    trace!("note_children: {:?}", element);
    let flags = context.shared.traversal_flags;

    // Loop over all the traversal children.
    for child_node in element.traversal_children() {
        let Some(child) = child_node.as_element() else {
            continue;
        };

        let mut child_data = child.mutate_data();
        let mut child_data = child_data.as_deref_mut();
        trace!(
            " > {:?} -> {:?} + {:?}, pseudo: {:?}",
            child,
            child_data.as_ref().map(|d| d.hint),
            propagated_hint,
            child.implemented_pseudo_element()
        );

        if let Some(ref mut child_data) = child_data {
            child_data.hint.insert(propagated_hint);

            // Handle element snapshots and invalidation of descendants and siblings
            // as needed.
            //
            // NB: This will be a no-op if there's no snapshot.
            child_data.invalidate_style_if_needed(
                child,
                context.shared,
                Some(&context.thread_local.stack_limit_checker),
                &mut context.thread_local.selector_caches,
            );
        }

        if D::element_needs_traversal(child, flags, child_data.map(|d| &*d)) {
            note_child(child_node);

            // Set the dirty descendants bit on the parent as needed, so that we
            // can find elements during the post-traversal.
            //
            // Note that these bits may be cleared again at the bottom of
            // recalc_style_at if requested by the caller.
            if !is_initial_style {
                if flags.for_animation_only() {
                    unsafe {
                        element.set_animation_only_dirty_descendants();
                    }
                } else {
                    unsafe {
                        element.set_dirty_descendants();
                    }
                }
            }
        }
    }
}

/// Clear style data for all the subtree under `root` (but not for root itself).
///
/// We use a list to avoid unbounded recursion, which we need to avoid in the
/// parallel traversal because the rayon stacks are small.
pub unsafe fn clear_descendant_data<E>(root: E)
where
    E: TElement,
{
    let mut parents = SmallVec::<[E; 32]>::new();
    parents.push(root);
    while let Some(p) = parents.pop() {
        for kid in p.traversal_children() {
            if let Some(kid) = kid.as_element() {
                // We maintain an invariant that, if an element has data, all its
                // ancestors have data as well.
                //
                // By consequence, any element without data has no descendants with
                // data.
                if kid.has_data() {
                    unsafe {
                        kid.clear_data();
                    }
                    parents.push(kid);
                }
            }
        }
    }

    // Make sure not to clear NODE_NEEDS_FRAME on the root.
    unsafe {
        root.clear_descendant_bits();
    }
}
