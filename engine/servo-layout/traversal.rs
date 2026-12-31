/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::sync::Arc;
use std::sync::atomic::Ordering;

use layout_api::{
    DangerousStyleElement, DangerousStyleNode, LayoutDamage, LayoutElement, LayoutNode,
};
use script::layout_dom::ServoLayoutNode;
use style::context::{QuirksMode, SequentialStyleScratch, SharedStyleContext, StyleContext};
use style::data::ElementData;
use style::dom::{NodeInfo, TElement, TNode};
use style::invalidation::element::restyle_hints::RestyleHint;
use style::properties::ComputedValues;
use style::selector_parser::RestyleDamage;
use style::traversal::{
    DomTraversal, SingleElementRestyleResult, recalc_style_at,
    restyle_single_style_attribute_element,
};
use style::traversal_flags::TraversalFlags;

use crate::BoxTree;
use crate::container_queries::{children_await_layout, has_to_await_layout, note_containers};
use crate::context::LayoutContext;
use crate::dom::{DOMLayoutData, NodeExt};
use crate::layout_box_base::LayoutBoxBase;
use crate::layout_root::LayoutRoot;

pub struct RecalcStyle<'a> {
    context: &'a LayoutContext<'a>,
    /// Sanderling: when true, layout is deferred for this pass, so skip cloning old styles
    /// and fade tracking.
    is_style_only: bool,
}

/// Sanderling: Outcome of [`RecalcStyle::try_restyle_single_style_attribute`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SingleStyleAttrResult {
    /// Element was not eligible for the single-element inline-style fast path.
    NotEligible,
    /// Element was restyled completely and no children require traversal.
    Done,
    /// Element was restyled and affected direct children were marked for traversal.
    NeedsChildTraversal,
}

impl<'a> RecalcStyle<'a> {
    pub(crate) fn new(context: &'a LayoutContext<'a>, is_style_only: bool) -> Self {
        RecalcStyle {
            context,
            is_style_only,
        }
    }

    /// Sanderling: Attempts to restyle a single already-styled non-SVG, non-root element
    /// whose only pending hint is `RestyleHint::RESTYLE_STYLE_ATTRIBUTE`, bypassing
    /// `pre_traverse`, `driver::traverse_dom`, `VecDeque`, and O(depth) ancestor walks.
    pub(crate) fn try_restyle_single_style_attribute<'dom, E>(
        &self,
        element: E,
        scratch: &mut SequentialStyleScratch,
    ) -> SingleStyleAttrResult
    where
        E: DangerousStyleElement<'dom> + TElement,
        E::ConcreteNode: 'dom + DangerousStyleNode<'dom>,
    {
        let shared = &self.context.style_context;
        if shared.traversal_flags.for_animation_only() ||
            shared
                .traversal_flags
                .contains(TraversalFlags::ForCSSRuleChanges)
        {
            return SingleStyleAttrResult::NotEligible;
        }
        if element.is_root() ||
            element.is_svg_element() ||
            element.has_dirty_descendants() ||
            element.has_snapshot() ||
            !element.matches_user_and_content_rules() ||
            (shared.stylist.quirks_mode() == QuirksMode::Quirks &&
                element.is_html_document_body_element())
        {
            return SingleStyleAttrResult::NotEligible;
        }

        let layout_element = element.layout_element();
        if layout_element.style_data().is_none() {
            return SingleStyleAttrResult::NotEligible;
        }
        layout_element.ensure_presentational_hints();

        let Some(mut element_data) = element.mutate_data() else {
            return SingleStyleAttrResult::NotEligible;
        };
        if !element_data.has_styles() ||
            element_data.hint.bits() != RestyleHint::RESTYLE_STYLE_ATTRIBUTE.bits() ||
            !element_data.styles.pseudos.is_empty() ||
            element_data.styles.is_display_none()
        {
            return SingleStyleAttrResult::NotEligible;
        }
        let primary = element_data.styles.primary();
        if !primary.used_container_type().is_empty() || !primary.get_container_name().is_none() {
            return SingleStyleAttrResult::NotEligible;
        }

        let old_styles = (!self.is_style_only && element_data.damage.is_empty())
            .then(|| element_data.styles.clone());

        let outcome =
            restyle_single_style_attribute_element(self, element, &mut element_data, scratch);

        self.context
            .numbering
            .note_element(&element_data.styles, element_data.damage);

        if element_data
            .styles
            .get_primary()
            .is_some_and(|style| !style.used_container_type().is_empty())
        {
            self.context.has_containers.store(true, Ordering::Relaxed);
        }

        note_containers(
            element,
            element_data.styles.get_primary().map(|style| &**style),
        );

        if !self.is_style_only {
            let is_moving = element_data.damage == RestyleDamage::RECALCULATE_OVERFLOW;
            if let Some(old_styles) = &old_styles &&
                (is_moving || element_data.damage == RestyleDamage::REPAINT)
            {
                self.context.fades.add_if_fading(
                    element.as_node().opaque(),
                    old_styles,
                    &element_data.styles,
                    is_moving,
                );
            }
        }

        match outcome {
            SingleElementRestyleResult::Done => SingleStyleAttrResult::Done,
            SingleElementRestyleResult::NeedsChildTraversal => {
                SingleStyleAttrResult::NeedsChildTraversal
            },
        }
    }
}

/// Whether an element of an inline SVG may have to be drawn in another way after a style change.
/// Sanderling: for the outer `<svg>` element (`is_root_svg`), layout/WebRender handles its box,
/// effects, transforms, visibility, display, and sizing; only inherited properties affecting
/// serialized SVG children require re-serialization. For inner SVG elements, check only `width`
/// and `height` from `get_position()` instead of all layout-only position properties.
fn svg_looks_different(old: &ComputedValues, new: &ComputedValues, is_root_svg: bool) -> bool {
    if std::ptr::eq(old, new) {
        return false;
    }
    let (old_text, new_text) = (old.get_inherited_text(), new.get_inherited_text());
    let (old_font, new_font) = (old.get_font(), new.get_font());
    if old.get_inherited_svg() != new.get_inherited_svg() ||
        old_text.color != new_text.color ||
        old_text.letter_spacing != new_text.letter_spacing ||
        old_font.font_size != new_font.font_size ||
        old_font.font_family != new_font.font_family ||
        old_font.font_weight != new_font.font_weight ||
        old_font.font_style != new_font.font_style
    {
        return true;
    }
    if is_root_svg {
        return false;
    }
    let (old_box, new_box) = (old.get_box(), new.get_box());
    let (old_pos, new_pos) = (old.get_position(), new.get_position());
    old.get_svg() != new.get_svg() ||
        old.get_effects() != new.get_effects() ||
        old.get_inherited_box().visibility != new.get_inherited_box().visibility ||
        old_box.display != new_box.display ||
        old_box.transform != new_box.transform ||
        old_box.translate != new_box.translate ||
        old_box.rotate != new_box.rotate ||
        old_box.scale != new_box.scale ||
        old_box.transform_origin != new_box.transform_origin ||
        old_box.transform_box != new_box.transform_box ||
        old_pos.width != new_pos.width ||
        old_pos.height != new_pos.height
}

/// Whether HTML can be in this element of a drawing, see `foreign_objects`.
fn may_move_foreign_objects<'dom, E: DangerousStyleElement<'dom> + TElement>(element: E) -> bool {
    matches!(
        &**element.local_name(),
        "foreignObject" | "g" | "a" | "svg" | "switch"
    )
}

/// Whether the last layout found HTML in the drawing whose outer element this is.
fn has_foreign_objects<'dom, E: DangerousStyleElement<'dom> + TElement>(svg: E) -> bool {
    svg.layout_element()
        .as_node()
        .layout_data()
        .and_then(|data| data.as_any().downcast_ref::<DOMLayoutData>())
        .is_some_and(DOMLayoutData::has_foreign_objects)
}

impl<'dom, E> DomTraversal<E> for RecalcStyle<'_>
where
    E: DangerousStyleElement<'dom> + TElement,
    E::ConcreteNode: 'dom + DangerousStyleNode<'dom>,
{
    fn process_preorder<F>(
        &self,
        context: &mut StyleContext<E>,
        node: E::ConcreteNode,
        note_child: F,
    ) where
        F: FnMut(E::ConcreteNode),
    {
        let Some(dangerous_style_element) = node.as_element() else {
            return;
        };

        let layout_element = dangerous_style_element.layout_element();
        let had_style_data = layout_element.style_data().is_some();
        // Sanderling: style_data and layout_data are always initialized and cleared together,
        // so skip the redundant initialization check on already-styled elements.
        if !had_style_data {
            layout_element.initialize_style_and_layout_data::<DOMLayoutData>();
        }
        layout_element.ensure_presentational_hints();

        let mut element_data = dangerous_style_element.mutate_data().unwrap();
        if !had_style_data {
            element_data.damage = RestyleDamage::reconstruct();
        }

        // Sanderling: avoid cloning styles and running fade/container/SVG diff checks on
        // passthrough elements whose own style is not recomputed.
        let will_restyle = !had_style_data || element_data.restyle_kind(context.shared).is_some();
        if !will_restyle {
            recalc_style_at(
                self,
                context,
                dangerous_style_element,
                &mut element_data,
                note_child,
            );
            if !element_data.damage.is_empty() {
                self.context
                    .numbering
                    .note_element(&element_data.styles, element_data.damage);
                let is_in_svg = dangerous_style_element.is_svg_element() &&
                    dangerous_style_element
                        .traversal_parent()
                        .is_some_and(|parent| parent.is_svg_element());
                if is_in_svg {
                    element_data.damage = RestyleDamage::empty();
                    drop(element_data);
                    let mut root = None;
                    let mut ancestor = Some(dangerous_style_element);
                    while let Some(element) = ancestor.filter(|element| element.is_svg_element()) {
                        if **element.local_name() == *"svg" {
                            root = Some(element);
                        }
                        ancestor = element.traversal_parent();
                    }
                    if let Some(root) = root {
                        self.context
                            .image_resolver
                            .queue_svg_for_serialization(root.as_node().opaque());
                        if may_move_foreign_objects(dangerous_style_element) &&
                            has_foreign_objects(root)
                        {
                            dangerous_style_element.mutate_data().unwrap().damage =
                                RestyleDamage::reconstruct();
                        }
                    }
                }
            }
            return;
        }

        // Sanderling: an inline SVG is drawn from a copy that has its elements' styles in it.
        let is_svg = had_style_data && dangerous_style_element.is_svg_element();
        let is_in_svg = is_svg &&
            dangerous_style_element
                .traversal_parent()
                .is_some_and(|parent| parent.is_svg_element());
        let has_svg_changed = is_in_svg && !element_data.damage.is_empty();
        let old_svg_style = is_svg
            .then(|| element_data.styles.get_primary().cloned())
            .flatten();

        // Sanderling: see `fades`. Skip cloning old styles on style-only flushes since layout
        // is deferred and fades are not passed on.
        let old_styles = (!self.is_style_only &&
            had_style_data &&
            element_data.damage.is_empty() &&
            !is_in_svg)
            .then(|| element_data.styles.clone());

        recalc_style_at(
            self,
            context,
            dangerous_style_element,
            &mut element_data,
            note_child,
        );

        self.context
            .numbering
            .note_element(&element_data.styles, element_data.damage);

        if element_data
            .styles
            .get_primary()
            .is_some_and(|style| !style.used_container_type().is_empty())
        {
            self.context.has_containers.store(true, Ordering::Relaxed);
        }

        note_containers(
            dangerous_style_element,
            element_data.styles.get_primary().map(|style| &**style),
        );

        if !self.is_style_only {
            let is_moving = element_data.damage == RestyleDamage::RECALCULATE_OVERFLOW;
            if let Some(old_styles) = &old_styles &&
                (is_moving || element_data.damage == RestyleDamage::REPAINT)
            {
                self.context.fades.add_if_fading(
                    node.opaque(),
                    old_styles,
                    &element_data.styles,
                    is_moving,
                );
            }
        }

        // Sanderling: whether elements in a drawing have only now come into sight, or are gone.
        let has_display_changed = is_in_svg &&
            old_svg_style.as_ref().is_some_and(|old_style| {
                element_data
                    .styles
                    .get_primary()
                    .is_some_and(|new| new.get_box().display != old_style.get_box().display)
            });
        let looks_different = has_svg_changed ||
            old_svg_style.is_some_and(|old_style| {
                element_data
                    .styles
                    .get_primary()
                    .is_some_and(|new_style| svg_looks_different(&old_style, new_style, !is_in_svg))
            });
        // These have no boxes. All that a change needs is a new image of the outer element.
        if is_in_svg {
            element_data.damage = RestyleDamage::empty();
        }
        if looks_different {
            drop(element_data);
            let mut root = None;
            let mut ancestor = Some(dangerous_style_element);
            while let Some(element) = ancestor.filter(|element| element.is_svg_element()) {
                if **element.local_name() == *"svg" {
                    root = Some(element);
                }
                ancestor = element.traversal_parent();
            }
            if let Some(root) = root {
                self.context
                    .image_resolver
                    .queue_svg_for_serialization(root.as_node().opaque());
                // The boxes of HTML in the drawing are made together with that of the outer element.
                if is_in_svg &&
                    may_move_foreign_objects(dangerous_style_element) &&
                    (has_display_changed || has_foreign_objects(root))
                {
                    dangerous_style_element.mutate_data().unwrap().damage =
                        RestyleDamage::reconstruct();
                }
            }
        }
    }

    fn leaves_out_children(&self, element: E, data: &ElementData) -> bool {
        has_to_await_layout(element, data.styles.primary())
    }

    #[inline]
    fn needs_postorder_traversal() -> bool {
        false
    }

    fn process_postorder(&self, _style_context: &mut StyleContext<E>, _node: E::ConcreteNode) {
        panic!("this should never be called")
    }

    fn shared_context(&self) -> &SharedStyleContext<'_> {
        &self.context.style_context
    }
}

#[servo_tracing::instrument(skip_all)]
pub(crate) fn compute_damage_and_rebuild_box_tree<'dom>(
    box_tree: &mut Option<Arc<BoxTree>>,
    layout_context: &LayoutContext,
    dirty_root: ServoLayoutNode<'dom>,
    root_node: ServoLayoutNode<'dom>,
    damage_from_environment: LayoutDamage,
    layout_roots: &mut Vec<LayoutRoot<'dom>>,
    external_sct_events: &mut usize,
) -> LayoutDamage {
    // First process damage below the dirty root, returning the damage that
    // should be propagated upward into the clean part of the tree.
    let mut preserved_ics_above_layout_root = Vec::new();
    let layout_damage = compute_damage_and_rebuild_box_tree_below_dirty_root(
        layout_context,
        dirty_root,
        damage_from_environment,
        layout_roots,
        &mut preserved_ics_above_layout_root,
        external_sct_events,
    );

    // If there was no box tree at all at this point, a full box tree / fragment
    // tree layout is necessary and there is no point processing any other damage.
    if box_tree.is_none() {
        *box_tree = Some(Arc::new(BoxTree::construct(layout_context, root_node)));
        return layout_damage;
    }

    // Propagate the damage from the dirty part of the tree upward. In this part of
    // the traversal no elements can add damage, but they might isolate damage being
    // propagated upward between the dirty root and the root of the DOM.
    let layout_damage = compute_damage_and_rebuild_box_tree_above_dirty_root(
        layout_context,
        dirty_root,
        layout_damage,
        layout_roots,
        external_sct_events,
    );

    // We could not find a place in the middle of the tree to run box tree reconstruction,
    // so just rebuild the whole tree.
    if layout_damage.contains(LayoutDamage::DescendantHasBoxDamage) {
        *box_tree = Some(Arc::new(BoxTree::construct(layout_context, root_node)));
    }

    layout_damage
}

#[expect(unsafe_code)]
#[servo_tracing::instrument(skip_all)]
pub(crate) fn compute_damage_and_rebuild_box_tree_above_dirty_root<'dom>(
    layout_context: &LayoutContext,
    dirty_root: ServoLayoutNode<'dom>,
    layout_damage: LayoutDamage,
    layout_roots: &mut Vec<LayoutRoot<'dom>>,
    external_sct_events: &mut usize,
) -> LayoutDamage {
    // Cases where propagating damage up the tree is necessary:
    //
    // 1. Box tree layout of the dirty root is necessary, in which case we
    //    search for a place to re-run box tree layout and also invalidate
    //    all fragments and fragment caches to the root.
    // 2. Fragment tree layout needs to run again, in which case fragments
    //    and fragment caches need to be invalidated.
    // 3. Overflow is dirty, in which case overflow needs to be cleared.
    //
    // In every other case, just return early.
    let needs_fragment_tree_rebuild = layout_damage.contains(LayoutDamage::Relayout);
    let needs_overflow_recalculation = layout_damage.contains(LayoutDamage::RecalculateOverflow);
    let has_collected_layout_root =
        layout_damage.contains(LayoutDamage::DescendantCollectedAsLayoutRoot);
    if !needs_fragment_tree_rebuild &&
        !needs_overflow_recalculation &&
        !has_collected_layout_root
    {
        return layout_damage;
    }

    let mut damage_for_parent = layout_damage;
    let mut maybe_parent_node = unsafe { dirty_root.dangerous_flat_tree_parent() };
    while let Some(parent_node) = maybe_parent_node {
        let damage_set = ElementDamageSet {
            node: parent_node,
            from_parent: LayoutDamage::empty(),
            on_element: LayoutDamage::empty(),
            from_children: damage_for_parent,
            // Ancestors above the dirty root do not have damage, so will never subsume
            // any existing layout roots, but they may isolate upward flowing fragment
            // tree damage.
            incoming_layout_root_count: layout_roots.len(),
            incoming_preserved_ics_count: 0,
        };

        damage_for_parent =
            damage_set.apply_damage(layout_context, layout_roots, None, external_sct_events);
        maybe_parent_node = unsafe { parent_node.dangerous_flat_tree_parent() };
    }

    damage_for_parent
}

pub(crate) fn compute_damage_and_rebuild_box_tree_below_dirty_root<'dom>(
    layout_context: &LayoutContext,
    node: ServoLayoutNode<'dom>,
    damage_from_parent: LayoutDamage,
    layout_roots: &mut Vec<LayoutRoot<'dom>>,
    preserved_ics_above_layout_root: &mut Vec<ServoLayoutNode<'dom>>,
    external_sct_events: &mut usize,
) -> LayoutDamage {
    // Don't do any kind of damage propagation or box tree construction for non-Element
    // nodes, such as text and comments.
    let Some(element) = node.as_element() else {
        return damage_from_parent;
    };

    let (mut element_damage, is_display_none) = {
        let mut element_data = element.element_data_mut();
        (
            LayoutDamage::from(std::mem::take(&mut element_data.damage)),
            element_data.styles.is_display_none(),
        )
    };

    // Sanderling: unconditionally consume `has_dirty_layout_descendants` before `||` so the
    // deferred layout bit is always cleared even when `has_dirty_descendants()` is also true.
    let had_dirty_layout_descendants = element
        .style_data()
        .is_some_and(|data| data.take_dirty_layout_descendants());
    let has_dirty_descendants;
    #[expect(unsafe_code)]
    unsafe {
        let dangerous_style_element = element.dangerous_style_element();
        has_dirty_descendants =
            dangerous_style_element.has_dirty_descendants() || had_dirty_layout_descendants;
        dangerous_style_element.unset_dirty_descendants();
    };

    if is_display_none {
        if !element_damage.is_empty() {
            layout_context.fades.note_damage(node.opaque());
        }
        if element_damage.contains(LayoutDamage::RebuildStackingContextTree) &&
            !element_damage.contains(LayoutDamage::Relayout)
        {
            *external_sct_events += 1;
        }
        node.unset_all_boxes();
        return element_damage | damage_from_parent;
    }

    // Sanderling: the painter has the new opacity already. The next display list needs it too.
    if layout_context.fades.is_done(node.opaque()) {
        node.repair_style(&layout_context.style_context);
        element_damage = LayoutDamage::empty();
    } else if !element_damage.is_empty() {
        layout_context.fades.note_damage(node.opaque());
    }

    let mut damage_set = ElementDamageSet {
        node,
        from_parent: damage_from_parent,
        on_element: element_damage,
        from_children: LayoutDamage::empty(),
        incoming_layout_root_count: layout_roots.len(),
        incoming_preserved_ics_count: preserved_ics_above_layout_root.len(),
    };

    // Depending on the incoming damage, it can be isolated, meaning that some damage
    // doesn't get passed down to children.
    let damage_for_children = damage_set.isolate_incoming_damage();

    // Propagate damage to children and gather the resulting damage into `from_children`.
    damage_set.propagate_damage_to_children(
        layout_context,
        has_dirty_descendants,
        damage_for_children,
        layout_roots,
        preserved_ics_above_layout_root,
        external_sct_events,
    );

    // Apply the calculated damage to this element (perhaps triggering box tree layout),
    // and propagate resulting damage to ancestors.
    damage_set.apply_damage(
        layout_context,
        layout_roots,
        Some(preserved_ics_above_layout_root),
        external_sct_events,
    )
}

enum BoxDamageAction<'a> {
    RebuildAncestor,
    TryRebuild,
    InvalidateFragmentTreeBelowLayoutRoot,
    CollectLayoutRoot(LayoutRoot<'a>),
    InvalidateFragmentTreeAboveLayoutRoot,
    InvalidateScrollableOverflow,
    None,
}

impl BoxDamageAction<'_> {
    fn rebuilds_box(&self) -> bool {
        matches!(self, Self::RebuildAncestor | Self::TryRebuild)
    }
}

pub(crate) struct ElementDamageSet<'a> {
    node: ServoLayoutNode<'a>,
    pub from_parent: LayoutDamage,
    pub on_element: LayoutDamage,
    pub from_children: LayoutDamage,
    pub incoming_layout_root_count: usize,
    pub incoming_preserved_ics_count: usize,
}

impl<'a> ElementDamageSet<'a> {
    /// Given the damage on the element and damage from parents, determine which damage
    /// should be passed to children, returning that value.
    fn isolate_incoming_damage(&mut self) -> LayoutDamage {
        // Children only receive layout mode damage from their parents, except when an ancestor
        // needs to be completely rebuilt. In that case, descendants are rebuilt down to the
        // first independent formatting context, which should isolate that tree from further
        // box damage.
        let mut damage_for_children = (self.on_element | self.from_parent).only_layout_modes();
        let rebuild_children = self.on_element.contains(LayoutDamage::BoxDamage) ||
            (self.from_parent.contains(LayoutDamage::BoxDamage) &&
                !self.node.isolates_damage_for_damage_propagation());

        if rebuild_children {
            damage_for_children.insert(LayoutDamage::BoxDamage);
        } else if self.from_parent.contains(LayoutDamage::Relayout) &&
            !self.on_element.contains(LayoutDamage::Relayout) &&
            self.node.isolates_damage_for_damage_propagation()
        {
            // If not rebuilding the boxes for this node, but fragments need to be laid out
            // only because of an ancestor, fragment layout caches should still be valid when
            // crossing down into new independent formatting contexts.
            damage_for_children.remove(LayoutDamage::Relayout);
            self.from_parent.remove(LayoutDamage::Relayout);
        }

        damage_for_children
    }

    /// Given the damage the damage to children and whether or not this element had any
    /// dirty descendants, conditionally propagated damage to children and set the resulting
    /// damage from children on this [`ElementDamageSet`].
    fn propagate_damage_to_children(
        &mut self,
        layout_context: &LayoutContext<'_>,
        has_dirty_descendants: bool,
        damage_for_children: LayoutDamage,
        layout_roots: &mut Vec<LayoutRoot<'a>>,
        preserved_ics_above_layout_root: &mut Vec<ServoLayoutNode<'a>>,
        external_sct_events: &mut usize,
    ) {
        // Propagate damage into children, but only if:
        //  1. There is a descendant that was dirty / possibly restyled.
        //  2. We detected that we need to rebuild child boxes.
        //  3. An ancestor will be laid out and children need to have their fragment caches cleared.
        //
        // In other situations, such as when layout will not run at all or when we are
        // guaranteed that children are undamaged, we can skip traversing children entirely.
        if !children_await_layout(self.node) &&
            (has_dirty_descendants ||
                damage_for_children
                    .intersects(LayoutDamage::BoxDamage | LayoutDamage::Relayout))
        {
            for child in self.node.flat_tree_children() {
                if child.is_element() {
                    self.from_children |= compute_damage_and_rebuild_box_tree_below_dirty_root(
                        layout_context,
                        child,
                        damage_for_children,
                        layout_roots,
                        preserved_ics_above_layout_root,
                        external_sct_events,
                    );
                }
            }
        }
    }

    /// Given the damage from this element, the parent, and children, determine what action to
    /// take for this element's boxes and return the damage that should be propagated to parents.
    fn apply_damage(
        mut self,
        layout_context: &LayoutContext<'_>,
        layout_roots: &mut Vec<LayoutRoot<'a>>,
        preserved_ics_above_layout_root: Option<&mut Vec<ServoLayoutNode<'a>>>,
        external_sct_events: &mut usize,
    ) -> LayoutDamage {
        let only_layout_mode_damage =
            (self.from_parent | self.on_element | self.from_children).only_layout_modes();

        let invalidate_for_rebuild = || {
            self.node.unset_all_boxes();
            LayoutDamage::DescendantHasBoxDamage | LayoutDamage::Relayout
        };

        // This removes any dirty layout roots from descendants.
        let incoming_layout_root_count = self.incoming_layout_root_count;
        let discard_any_descendant_layout_roots = |layout_roots: &mut Vec<LayoutRoot>| {
            layout_roots.truncate(incoming_layout_root_count);
        };

        let action = self.box_damage_action();
        let will_rebuild_box = action.rebuilds_box();
        let damage_for_parent = match action {
            BoxDamageAction::TryRebuild => {
                discard_any_descendant_layout_roots(layout_roots);
                if let Some(preserved) = preserved_ics_above_layout_root {
                    preserved.truncate(self.incoming_preserved_ics_count);
                }

                // Sanderling: if this node is a valid `LayoutRoot` whose own outer style/box did
                // not change (only its children/contents need rebuilding), rebuild its internal
                // box tree while preserving its `Fragment::LayoutRoot` handle and collect it as a
                // `LayoutRoot` instead of propagating `Relayout` to the entire page.
                let layout_root_for_rebuild = if !self.from_parent.contains(LayoutDamage::Relayout) &&
                    let Ok(layout_root) = LayoutRoot::try_from(self.node) &&
                    layout_root.supports_in_place_rebuild() &&
                    layout_root.can_collect_with_element_damage(self.on_element)
                {
                    layout_root.prepare_for_in_place_rebuild()
                } else {
                    None
                };

                if self
                    .node
                    .rebuild_box_tree_from_independent_formatting_context(layout_context)
                {
                    if let Some((layout_root, saved_fragment)) = layout_root_for_rebuild {
                        if self
                            .on_element
                            .contains(LayoutDamage::RebuildStackingContextTree)
                        {
                            *external_sct_events += 1;
                        }
                        layout_root.restore_after_in_place_rebuild(saved_fragment);
                        let isolates_overflow =
                            !self.on_element.contains(LayoutDamage::RecalculateOverflow) &&
                                layout_root.isolates_scrollable_overflow();
                        layout_roots.push(layout_root);
                        // Sanderling: do not propagate `RecomputeInlineContentSizes` up through
                        // clean ancestors — `InFlowLayoutRootInputs::layout` verifies
                        // `old_cached_inline_content_size` unchanged (and fallback/discard paths
                        // forget ancestor caches). Omit `RecalculateOverflow` when this in-flow
                        // scroll container isolates child overflow from ancestors.
                        let overflow_damage = if isolates_overflow {
                            LayoutDamage::RebuildStackingContextTree
                        } else {
                            LayoutDamage::RecalculateOverflow
                        };
                        overflow_damage | LayoutDamage::DescendantCollectedAsLayoutRoot
                    } else {
                        // In this case, we have rebuilt the box tree from this point and we do not
                        // have to propagate rebuild box tree damage up the tree any further.
                        LayoutDamage::Relayout | LayoutDamage::RecomputeInlineContentSizes
                    }
                } else {
                    // A descendant needs to be rebuilt, but couldn't be rebuilt here,
                    // because this node was an not a rebuild-compatible independent
                    // formatting context. In this case do the same thing as if we needed
                    // to rebuild an ancestor.
                    invalidate_for_rebuild()
                }
            },
            BoxDamageAction::RebuildAncestor => {
                // In this case an ancestor needs to be completely rebuilt.
                //
                // This means that this box is no longer valid and also needs to be rebuilt
                // (perhaps some of its descendants do not though). In this case, unset all existing
                // boxes for the node and ensure that the appropriate rebuild-type damage
                // propagates up the tree.
                discard_any_descendant_layout_roots(layout_roots);
                if let Some(preserved) = preserved_ics_above_layout_root {
                    preserved.truncate(self.incoming_preserved_ics_count);
                }
                invalidate_for_rebuild()
            },
            BoxDamageAction::InvalidateFragmentTreeBelowLayoutRoot => {
                // In this case, this node's boxes are preserved! It's possible that we still need
                // to run fragment tree layout in this subtree due to an ancestor, this node, or a
                // descendant changing style. In that case, we ask the `LayoutBoxBase` to clear
                // any cached information that cannot be used.
                // Sanderling: if descendant `LayoutRoot`s are discarded here, forget any
                // inline-content-size caches preserved above them and propagate
                // `RecomputeInlineContentSizes`.
                if layout_roots.len() > self.incoming_layout_root_count {
                    for root in &layout_roots[self.incoming_layout_root_count..] {
                        root.forget_box_tree_ancestors_up_to(self.node);
                    }
                    if let Some(preserved) = preserved_ics_above_layout_root {
                        for node in preserved.drain(self.incoming_preserved_ics_count..) {
                            node.with_layout_box_base_including_pseudos(
                                LayoutBoxBase::forget_layout,
                            );
                        }
                    }
                    self.from_children
                        .insert(LayoutDamage::RecomputeInlineContentSizes);
                }
                discard_any_descendant_layout_roots(layout_roots);

                let mut damage_for_parent =
                    (self.on_element | self.from_children) | self.from_parent.only_layout_modes();

                // This node also needed new fragment tree layout, so if any descendant
                // was collected as a layout root, it's now discarded. This means we
                // should also clear the damage (though harmless as Relayout takes
                // precedence) indicating that there was a collected layout root.
                damage_for_parent.remove(LayoutDamage::DescendantCollectedAsLayoutRoot);

                let mut inline_size_depends_on_content = false;
                self.node.with_layout_box_base_including_pseudos(|base| {
                    inline_size_depends_on_content |=
                        base.invalidate_caches_for_fragment_tree_layout(&self);
                });

                self.adjust_inline_content_size_damage(
                    &mut damage_for_parent,
                    inline_size_depends_on_content,
                );

                damage_for_parent
            },
            BoxDamageAction::CollectLayoutRoot(layout_root) => {
                // A layout root should only be collected if a parent node does not
                // produce damage requiring a fragment tree layout. This is essential
                // to ensure the invariant that layout roots are only collected when
                // they isolate damage from ancestors. If an ancestor has damage, a
                // layout root's final position depends on that ancestor's layout
                // and should never be a collected layout root.
                debug_assert!(!self.from_parent.contains(LayoutDamage::Relayout));

                // Sanderling: snapshot the previously cached inline content size before
                // `invalidate_caches` clears it so in-flow layout roots can verify it unchanged.
                layout_root.snapshot_inline_content_size();

                // Sanderling: if this outer `LayoutRoot` subsumes descendant `LayoutRoot`s,
                // forget preserved inline-content-size caches on intermediate nodes between
                // them and this root, and ensure this root clears its own cached inline size.
                if layout_roots.len() > self.incoming_layout_root_count {
                    for root in &layout_roots[self.incoming_layout_root_count..] {
                        root.forget_box_tree_ancestors_up_to(self.node);
                    }
                    if let Some(preserved) = preserved_ics_above_layout_root {
                        for node in preserved.drain(self.incoming_preserved_ics_count..) {
                            node.with_layout_box_base_including_pseudos(
                                LayoutBoxBase::forget_layout,
                            );
                        }
                    }
                    self.from_children
                        .insert(LayoutDamage::RecomputeInlineContentSizes);
                }

                // This removes any dirty layout roots from descendants and then adds this
                // node as a dirty layout root. As this node itself as a dirty layout
                // root, it subsumes all dirty descendant layout roots.
                if self
                    .on_element
                    .contains(LayoutDamage::RebuildStackingContextTree)
                {
                    *external_sct_events += 1;
                }
                discard_any_descendant_layout_roots(layout_roots);
                let isolates_overflow =
                    !self.on_element.contains(LayoutDamage::RecalculateOverflow) &&
                        layout_root.isolates_scrollable_overflow();
                layout_roots.push(layout_root);

                self.node.with_layout_box_base_including_pseudos(|base| {
                    base.invalidate_caches(&self);
                    base.clear_scrollable_overflow_all_on_fragments();
                    base.mark_fragments_as_descendants_changed();
                });
                let overflow_damage = if isolates_overflow {
                    LayoutDamage::RebuildStackingContextTree
                } else {
                    LayoutDamage::RecalculateOverflow
                };
                overflow_damage | LayoutDamage::DescendantCollectedAsLayoutRoot
            },
            BoxDamageAction::InvalidateFragmentTreeAboveLayoutRoot => {
                // Damage propagation works exactly the same at the point the layout root is collected
                // and above it. Layout caches are invalidated and damage is adjusted, maybe limited
                // inline content size recalculation.
                if self
                    .on_element
                    .contains(LayoutDamage::RebuildStackingContextTree)
                {
                    *external_sct_events += 1;
                }
                let needs_overflow = (self.on_element | self.from_children)
                    .contains(LayoutDamage::RecalculateOverflow);
                let mut damage_for_parent = if needs_overflow {
                    LayoutDamage::RecalculateOverflow
                } else {
                    LayoutDamage::RebuildStackingContextTree
                } | LayoutDamage::DescendantCollectedAsLayoutRoot;

                let preserved_ics = self.on_element.is_empty() &&
                    !self
                        .from_children
                        .contains(LayoutDamage::RecomputeInlineContentSizes);
                let mut inline_size_depends_on_content = false;
                self.node.with_layout_box_base_including_pseudos(|base| {
                    inline_size_depends_on_content |= base.invalidate_caches(&self);
                    if needs_overflow {
                        // Sanderling: clear ancestor scrollable overflow so in-place layout root
                        // updates recompute parent scrollable overflow on demand.
                        base.clear_scrollable_overflow_all_on_fragments();
                    }
                    base.mark_fragments_as_descendants_changed();
                });
                if preserved_ics && let Some(preserved) = preserved_ics_above_layout_root {
                    preserved.push(self.node);
                }
                self.adjust_inline_content_size_damage(
                    &mut damage_for_parent,
                    inline_size_depends_on_content,
                );

                damage_for_parent
            },
            BoxDamageAction::InvalidateScrollableOverflow => {
                // In this case the node's fragments are preserved, but it or one of its descendants
                // had scrollable overflow damage, which means that scrollable overflow should be
                // cleared. This causes it to be recalculated the next time it's queried.
                if self
                    .on_element
                    .contains(LayoutDamage::RebuildStackingContextTree)
                {
                    *external_sct_events += 1;
                }
                self.node.with_layout_box_base_including_pseudos(|base| {
                    base.clear_scrollable_overflow_all_on_fragments();
                });
                only_layout_mode_damage
            },
            BoxDamageAction::None => {
                if self
                    .on_element
                    .contains(LayoutDamage::RebuildStackingContextTree)
                {
                    *external_sct_events += 1;
                }
                only_layout_mode_damage
            },
        };

        // If this element's boxes are preserved and its style has changed, whether or not
        // we run fragment tree layout, we need to update any preserved layout data
        // structures' style references.
        if !self.on_element.is_empty() && !will_rebuild_box {
            self.node.repair_style(&layout_context.style_context);
        }

        damage_for_parent
    }

    fn box_damage_action(&self) -> BoxDamageAction<'a> {
        // When a parent box is going to be reconstructed, that overrides everything else.
        if self
            .from_parent
            .contains(LayoutDamage::DescendantHasBoxDamage)
        {
            return BoxDamageAction::RebuildAncestor;
        }

        // When this element or one of its descendants needs to be reconstructed, try to
        // rebuild it here. If that fails, an ancestor box will be reconstructed instead.
        let element_and_children_damage = self.on_element | self.from_children;
        if element_and_children_damage.contains(LayoutDamage::DescendantHasBoxDamage) {
            return BoxDamageAction::TryRebuild;
        }

        if element_and_children_damage.contains(LayoutDamage::Relayout) &&
            !self.from_parent.contains(LayoutDamage::Relayout) &&
            let Ok(layout_root) = LayoutRoot::try_from(self.node) &&
            layout_root.can_collect_with_element_damage(self.on_element)
        {
            return BoxDamageAction::CollectLayoutRoot(layout_root);
        }

        // If this element needs a new fragment layout, then invalidate fragment caches
        // clear the resulting fragments, and clear scrollable overflow.
        if (self.from_parent | element_and_children_damage).contains(LayoutDamage::Relayout) {
            return BoxDamageAction::InvalidateFragmentTreeBelowLayoutRoot;
        }

        // If one of this element's descendants was collected as a layout root, then
        // invalidate fragment caches and clear scrollable overflow.
        if self
            .from_children
            .contains(LayoutDamage::DescendantCollectedAsLayoutRoot)
        {
            return BoxDamageAction::InvalidateFragmentTreeAboveLayoutRoot;
        }

        // If the scrollable overflow of this element has changed, invalidate the
        // scrollable overflow.
        if element_and_children_damage.contains(LayoutDamage::RecalculateOverflow) {
            return BoxDamageAction::InvalidateScrollableOverflow;
        }

        BoxDamageAction::None
    }

    fn adjust_inline_content_size_damage(
        &self,
        damage_for_parent: &mut LayoutDamage,
        inline_size_depends_on_content: bool,
    ) {
        let children_need_inline_content_size_recalculation = self
            .from_children
            .contains(LayoutDamage::RecomputeInlineContentSizes) &&
            inline_size_depends_on_content;
        damage_for_parent.set(
            LayoutDamage::RecomputeInlineContentSizes,
            !self.on_element.is_empty() || children_need_inline_content_size_recalculation,
        );
    }
}
