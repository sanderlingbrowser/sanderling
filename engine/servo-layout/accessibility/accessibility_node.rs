/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::fmt::Debug;

use accesskit::{Action, Affine, NodeId, Role};
use app_units::Au;
use bitflags::bitflags;
use euclid::Rect;
use layout_api::{AccessibilityDamage, BoxAreaType, LayoutElement, LayoutNode, LayoutNodeType};
use log::trace;
use num_traits::ToPrimitive;
use script::layout_dom::{ServoLayoutElement, ServoLayoutNode};
use servo_base::print_tree::PrintTree;
use servo_base::text::RangeAny;
use servo_config::pref;
use style::computed_values::visibility::T as Visibility;
use style::dom::{NodeInfo, OpaqueNode};
use style::values::specified::box_::DisplayOutside;
use style_traits::CSSPixel;
use webrender_api::units::LayoutVector2D;

use super::accessibility_tree::{AccessibilityTree, AccessibilityUpdate, TreeChange};
use super::properties::{NameParts, one_line, properties};
use crate::ArcRefCell;
use crate::accessibility::AccessibilityContext;
use crate::cell::WeakRefCell;
use crate::query::{BoxAreaInclusion, Movement, process_box_area_request};

/// Convert a rectangle as layout reports it into the one [`accesskit`] wants.
fn au_rect_to_accesskit_rect(rect: Rect<Au, CSSPixel>) -> accesskit::Rect {
    accesskit::Rect::new(
        rect.min_x().to_f64_px(),
        rect.min_y().to_f64_px(),
        rect.max_x().to_f64_px(),
        rect.max_y().to_f64_px(),
    )
}

fn scroll_offset_to_affine(layout_vector: LayoutVector2D) -> Affine {
    Affine::translate((
        -layout_vector.x.to_f64().unwrap_or(0.),
        -layout_vector.y.to_f64().unwrap_or(0.),
    ))
}

pub(super) struct AccessibilityNode {
    /// The unique ID for the node. This is used both as a key in [`AccessibilityTree`]'s cache of
    /// nodes, and as an identifier in [`accesskit`] datastructures: [`accesskit::Node`]s,
    /// [`accesskit::TreeUpdate`]s and [`accesskit::ActionRequest`]s.
    id: NodeId,
    /// The computed [`accesskit::Node`] data. This will be copied and serialized into a
    /// [`accesskit::TreeUpdate`] whenever it is changed during an update.
    accesskit_node: accesskit::Node,
    /// This node's parent, if any.
    parent_node: Option<WeakRefCell<AccessibilityNode>>,
    /// All this node's children.
    child_nodes: Vec<ArcRefCell<AccessibilityNode>>,
    /// The [`OpaqueNode`] for the DOM node which corresponds to this accessibility node, if any.
    /// An accessibility node may not correspond to a DOM node if it corresponds to a
    /// pseudo-element, or in a test.
    opaque_node: Option<OpaqueNode>,
    /// This node's scroll offset, if it is a scroll container which has scrolled. This is used to
    /// translate this node's children.
    scroll_offset: Option<LayoutVector2D>,
    /// Any dirty state for the current update.
    dirty_state: DirtyState,
    /// Added for Sanderling: what its name is made of.
    names: NameParts,
    /// Added for Sanderling: the words of a piece of text that is not on the screen. They can still
    /// name something else.
    unshown_text: Option<String>,
    /// Added for Sanderling: hidden by an attribute, and hidden by its style. One of them is enough.
    is_kept_out: bool,
    is_unshown: bool,
}

impl AccessibilityNode {
    pub(super) fn new(id: NodeId) -> Self {
        Self::new_with_role(id, Role::Unknown)
    }

    pub(super) fn new_with_role(id: NodeId, role: Role) -> Self {
        Self {
            id,
            accesskit_node: accesskit::Node::new(role),
            parent_node: None,
            child_nodes: vec![],
            opaque_node: None,
            scroll_offset: None,
            dirty_state: DirtyState::empty(),
            names: NameParts::default(),
            unshown_text: None,
            is_kept_out: false,
            is_unshown: false,
        }
    }

    /// Update this node and its subtree based on damage from the DOM.
    ///
    /// - First, if this node has damage from the DOM to be resolved, update the node from the DOM
    ///   tree, recursively populating any new children.
    /// - Next, recursively call this method for any children which are dirty, or have dirty
    ///   descendants.
    /// - Finally, update any properties on this node which are may have changed due to other
    ///   changes in the tree.
    ///
    /// At the end of this method, both `has_dirty_descendants` and `is_dirty` should be false for
    /// this node and all its descendants.
    pub(super) fn update_subtree<'update>(
        &mut self,
        ref_self: ArcRefCell<Self>,
        damage_from_parent: AccessibilityDamage,
        hidden: bool,
        context: &AccessibilityContext,
        tree: &mut AccessibilityTree,
        update: &mut AccessibilityUpdate<'update>,
    ) -> LocalAccessibilityDamage {
        let mut local_damage = LocalAccessibilityDamage::empty();

        let dom_node = update.take_dom_node(&self.id);
        let damage = update.take_damage(&self.id) | damage_from_parent;
        let mut children_changed = false;

        if let Some(dom_node) = dom_node {
            local_damage.insert(self.update_properties_and_children_from_dom_node(
                &ref_self, &dom_node, damage, tree, update,
            ));
            local_damage
                .insert(self.update_node_from_layout(&dom_node, damage, hidden, context, update));

            if local_damage.contains(LocalAccessibilityDamage::SubtreeChanged) {
                children_changed = true;
            }

            self.dirty_state -= DirtyState::HasDamage;
        }

        let layout_damage = damage & AccessibilityDamage::Layout;
        if self.dirty_state.descendant_has_damage() || !layout_damage.is_empty() {
            for child_node in self.children() {
                let child_node_ref = child_node.clone();
                let mut child_node = child_node.borrow_mut();
                let child_local_damage = child_node.update_subtree(
                    child_node_ref,
                    layout_damage,
                    hidden || self.is_hidden(),
                    context,
                    tree,
                    update,
                );
                if !child_local_damage.is_empty() {
                    local_damage.insert(LocalAccessibilityDamage::SubtreeChanged);
                    if child_local_damage.contains(LocalAccessibilityDamage::VisibilityChanged) {
                        children_changed = true;
                    }
                }
            }
        }
        self.dirty_state -= DirtyState::DescendantHasDamage;

        if children_changed && let Some(scroll_offset) = self.scroll_offset {
            // If this node may have new, or newly-visible, children, update their scroll offsets.
            self.set_scroll_offset(scroll_offset, update);
        }

        local_damage.insert(self.update_node_local(local_damage, update));

        if self.dirty_state.updated() {
            update.add(self);
        }

        local_damage
    }

    /// Update each of this node's ancestors based on changes which have already been applied in the
    /// tree.
    pub(super) fn update_ancestors(
        &self,
        local_damage: LocalAccessibilityDamage,
        update: &mut AccessibilityUpdate,
    ) {
        if local_damage.is_empty() {
            return;
        }
        for node in self.ancestors() {
            let mut node = node.borrow_mut();
            node.update_node_local(LocalAccessibilityDamage::SubtreeChanged, update);
            node.dirty_state -= DirtyState::DescendantHasDamage;
            if node.dirty_state.updated() {
                update.add(&mut node);
            }
        }
    }

    pub(super) fn initialize_from_dom_node(&mut self, dom_node: &ServoLayoutNode) {
        self.opaque_node = Some(dom_node.opaque());
        if let Some(dom_element) = dom_node.as_element() {
            let local_name = dom_element.local_name().to_ascii_lowercase();
            self.set_html_tag(&local_name);
        }
    }

    /// Update the given [`AccessibilityNode`] from its corresponding DOM node and
    /// [`AccessibilityDamage`].
    /// If it has new children, those will be created here, but not yet populated.
    // Any changed nodes will be added to the given [`AccessibilityUpdate`].
    fn update_properties_and_children_from_dom_node<'update>(
        &mut self,
        ref_self: &ArcRefCell<Self>,
        dom_node: &ServoLayoutNode<'update>,
        dom_damage: AccessibilityDamage,
        tree: &mut AccessibilityTree,
        update: &mut AccessibilityUpdate<'update>,
    ) -> LocalAccessibilityDamage {
        let mut local_damage = LocalAccessibilityDamage::empty();

        if dom_damage.is_empty() {
            return local_damage;
        }

        // We check for layout damage here because we need to walk the DOM children of nodes with
        // layout damage in order to be able to recompute their bounds. Text nodes don't have
        // child nodes, so if the only damage is layout, we can early return here.
        if dom_damage == AccessibilityDamage::Layout && dom_node.is_text_node() {
            return local_damage;
        }

        update.counters.nodes_updated_from_dom += 1;

        if dom_damage.intersects(AccessibilityDamage::Node) {
            local_damage.insert(self.update_properties_from_dom_node(dom_node, update));
        }

        if dom_damage.intersects(AccessibilityDamage::Children | AccessibilityDamage::Layout) {
            // If this node has damage from layout, this ensures that all of its children have
            // their corresponding DOM nodes in `update`.
            local_damage
                .insert(self.update_children_from_dom_node(ref_self, dom_node, tree, update));
        }

        local_damage
    }

    /// Update this node's [`Self::children`] from its corresponding DOM node.
    /// If it has new children, those will be created here, but not yet populated.
    fn update_children_from_dom_node<'update>(
        &mut self,
        ref_self: &ArcRefCell<AccessibilityNode>,
        dom_node: &ServoLayoutNode<'update>,
        tree: &mut AccessibilityTree,
        update: &mut AccessibilityUpdate<'update>,
    ) -> LocalAccessibilityDamage {
        let mut remaining_dom_children = dom_node.flat_tree_children().peekable();
        let mut old_child_ids = self.child_ids().iter().peekable();

        // Iterate over existing children and DOM children while they match. No action is necessary
        // for these nodes.
        let mut unchanged_count = 0usize;
        while let Some(&old_id) = old_child_ids.peek() &&
            let Some(dom_child) = remaining_dom_children.peek()
        {
            if tree.existing_id_for_opaque(dom_child.opaque()) == Some(*old_id) {
                update.insert_dom_node(*old_id, *dom_child);
                unchanged_count += 1;
                old_child_ids.next();
                remaining_dom_children.next();
            } else {
                break;
            }
        }

        // If we iterated over all the DOM children without finding any changes, we're done.
        if old_child_ids.peek().is_none() && remaining_dom_children.peek().is_none() {
            return LocalAccessibilityDamage::empty();
        }

        // Remove all child nodes after the first `unchanged_count`.
        self.child_nodes.truncate(unchanged_count);
        let mut new_child_ids = Vec::from(self.child_ids());
        for removed_child_id in new_child_ids.split_off(unchanged_count) {
            update.set_tree_state_change(removed_child_id, TreeChange::Removed);
        }

        // Then, (re-)add all the remaining DOM children. Note that this means that some children
        // may end up being "Moved" even though they haven't changed parents, and may even be in the
        // same position as previously.
        let weak_self = ref_self.downgrade();
        for dom_child in remaining_dom_children {
            let (child_id, child_ref) = tree.get_or_create_node(&dom_child, update);
            // TODO(#47162): Since we need to update bounds for all nodes, we need to ensure every
            // AccessibilityNode has a corresponding DOM node available to be retrieved from the
            // AccessibilityUpdate. Once we no longer update bounds on all nodes, we won't need to
            // add all nodes like this.
            update.insert_dom_node(child_id, dom_child);

            // Update self.child_nodes in place.
            self.child_nodes.push(child_ref.clone());
            new_child_ids.push(child_id);

            let mut child = child_ref.borrow_mut();
            child.parent_node = Some(weak_self.clone());

            if update.is_new(&child_id) {
                self.dirty_state |= DirtyState::DescendantHasDamage;
            } else {
                update.set_tree_state_change(child_id, TreeChange::PendingMove);
            }

            self.dirty_state
                .propagate_descendant_has_damage(child.dirty_state);
        }

        // We can't update the AccessKit node's `children` in place, so we build up the full list
        // and then set it here.
        self.accesskit_node.set_children(new_child_ids);
        self.dirty_state |= DirtyState::Updated;

        LocalAccessibilityDamage::SubtreeChanged
    }

    /// Update this node's properties from its corresponding DOM node.
    fn update_properties_from_dom_node(
        &mut self,
        dom_node: &ServoLayoutNode,
        update: &mut AccessibilityUpdate,
    ) -> LocalAccessibilityDamage {
        if let Some(dom_element) = dom_node.as_element() {
            self.set_properties_from_dom_element(&dom_element, update)
        } else if dom_node.type_id() == Some(LayoutNodeType::Text) {
            self.unshown_text = Some(one_line_kept_apart(&dom_node.text_content()));
            self.set_role(Role::TextRun)
        } else {
            self.set_role(Role::GenericContainer)
        }
    }

    /// Changed for Sanderling: with everything in `properties.rs`, where there were only a few roles.
    fn set_properties_from_dom_element(
        &mut self,
        element: &ServoLayoutElement<'_>,
        update: &mut AccessibilityUpdate,
    ) -> LocalAccessibilityDamage {
        let mut new = properties(element);
        let mut local_damage = LocalAccessibilityDamage::empty();
        self.is_kept_out = new.is_hidden;
        local_damage.insert(self.update_hidden());
        new.names.is_block = self.names.is_block;
        if new.names != self.names {
            self.names = new.names;
            update.note_name_due(self.id, true);
            local_damage.insert(LocalAccessibilityDamage::TextChanged);
        }

        // What comes from elsewhere stays.
        let old = &self.accesskit_node;
        let node = &mut new.node;
        node.set_children(old.children().to_vec());
        if let Some(bounds) = old.bounds() {
            node.set_bounds(bounds);
        }
        if let Some(transform) = old.transform() {
            node.set_transform(*transform);
        }
        if old.is_hidden() {
            node.set_hidden();
        }
        if let Some(tree) = old.tree_id() {
            node.set_tree_id(tree);
        }
        if let Some(label) = old.label() {
            node.set_label(label);
        }
        if let Some(description) = old.description() {
            node.set_description(description);
        }
        if node.value().is_none() && let Some(value) = old.value() {
            node.set_value(value);
        }
        if old.clips_children() {
            node.set_clips_children();
        }
        if old.is_line_breaking_object() {
            node.set_is_line_breaking_object();
        }
        macro_rules! keep {
            ($($get:ident $set:ident)*) => {
                $(if node.$get().is_none() && let Some(value) = old.$get() {
                    node.$set(value);
                })*
            };
        }
        keep! {
            row_count set_row_count
            column_count set_column_count
            row_index set_row_index
            column_index set_column_index
            position_in_set set_position_in_set
            size_of_set set_size_of_set
        }
        if *node != *old {
            local_damage.insert(if node.role() == old.role() {
                LocalAccessibilityDamage::TextChanged
            } else {
                LocalAccessibilityDamage::RoleChanged
            });
            self.accesskit_node = new.node;
            self.dirty_state |= DirtyState::Updated;
        }
        local_damage
    }

    /// Update this node's bounds from the current layout geometry.
    fn update_node_from_layout(
        &mut self,
        dom_node: &ServoLayoutNode<'_>,
        layout_damage: AccessibilityDamage,
        hidden: bool,
        context: &AccessibilityContext,
        update: &mut AccessibilityUpdate,
    ) -> LocalAccessibilityDamage {
        let mut local_damage = LocalAccessibilityDamage::empty();

        // Don't update bounds on nodes in hidden subtrees.
        if hidden || !layout_damage.intersects(AccessibilityDamage::Layout) {
            return local_damage;
        }

        // Added for Sanderling: the page in a frame has a tree of its own, which belongs here.
        let frame = dom_node.iframe_pipeline_id().map(accesskit::TreeId::from);
        if frame != self.accesskit_node.tree_id() {
            match frame {
                Some(frame) => self.accesskit_node.set_tree_id(frame),
                None => self.accesskit_node.clear_tree_id(),
            }
            self.dirty_state |= DirtyState::Updated;
        }

        if let Some(dom_element) = dom_node.as_element() &&
            dom_element.style_data().is_some()
        {
            let data = dom_element.element_data();
            let style = data.styles.primary();
            let display = style.get_display();
            if display.is_none() {
                self.clear_bounds();
            }
            // Changed for Sanderling: nobody sees what is invisible either, unless something in it is
            // visible again.
            self.is_unshown = display.is_none() ||
                (style.get_inherited_box().visibility != Visibility::Visible &&
                    !has_visible_element(dom_node));
            local_damage.insert(self.update_hidden());
            let is_block = !display.is_inline_flow() && !display.is_contents();
            if is_block != self.names.is_block {
                self.names.is_block = is_block;
                local_damage.insert(LocalAccessibilityDamage::TextChanged);
            }
            // Text before and after it is on other lines.
            let breaks_lines = is_block && display.outside() != DisplayOutside::Inline;
            if breaks_lines != self.accesskit_node.is_line_breaking_object() {
                if breaks_lines {
                    self.accesskit_node.set_is_line_breaking_object();
                } else {
                    self.accesskit_node.clear_is_line_breaking_object();
                }
                self.dirty_state |= DirtyState::Updated;
            }
        } else if dom_node.is_text_node() {
            if let Some(layout_data) = dom_node.layout_data() &&
                let Some(rendered_text) = layout_data.rendered_text(RangeAny::new(None, None)) &&
                !rendered_text.is_empty()
            {
                trace!("node text content = {rendered_text:?}");
                // FIXME: this should take into account editing selection units (grapheme clusters?)
                local_damage.insert(self.set_value(rendered_text.as_str()));
                self.is_unshown = is_invisible_text(dom_node);
            } else {
                self.is_unshown = true;
            };
            local_damage.insert(self.update_hidden());

            return local_damage;
        }

        if self.is_hidden() {
            return local_damage;
        }

        update.counters.nodes_updated_bounds += 1;

        // Border box without transforms. Bounds are in CSS pixels, relative to the document origin;
        // scroll containers set translations on their child nodes, and the embedder's graft node
        // carries the transform that composes them into AccessKit's coordinate space (see the
        // "Coordinates" section of
        // <https://docs.rs/accesskit/latest/accesskit/struct.Node.html>).
        // TODO(#47166): This doesn't take any CSS transforms into account.
        let bounds = process_box_area_request(
            context.layout_thread,
            &Movement::ByTree(context.stacking_context_tree),
            *dom_node,
            BoxAreaType::Border,
            BoxAreaInclusion::Inlines,
        )
        .map(au_rect_to_accesskit_rect);

        // For now only nodes with a box of their own get bounds; anything else, including
        // `display: none` content, gets its bounds cleared. That leaves two kinds of nodes
        // without geometry which assistive technology would like to have some:
        //
        // TODO(#47164): A text node never has bounds of its own: `LayoutBox::Text` has no
        // `LayoutBoxBase`, and `Fragment::Text` has no box area, so the query above always returns
        // `None` for one. Text nodes should get the union of the rectangles of their own
        // `Fragment::Text` fragments, once `cumulative_box_area_rect()` can handle those.
        //
        // TODO(#47163): A `display: contents` element generates no box either. Other
        // engines (Blink, WebKit, Gecko) compute its bounds as the union of the bounding boxes of
        // its rendered descendants.
        match bounds {
            Some(bounds) => self.set_bounds(bounds),
            None => self.clear_bounds(),
        }
        local_damage
    }

    /// Update this node's properties based on changes already made to the accessibility tree.
    /// For example, if there were nodes added or removed in its subtree, its computed text may have
    /// changed, so that will be recomputed here.
    /// If any changes are made, add this node to the given [`AccessibilityUpdate`].
    fn update_node_local(
        &mut self,
        local_damage: LocalAccessibilityDamage,
        update: &mut AccessibilityUpdate,
    ) -> LocalAccessibilityDamage {
        let new_damage = LocalAccessibilityDamage::empty();
        if local_damage.is_empty() {
            return new_damage;
        }

        update.counters.nodes_updated_from_tree += 1;

        // Changed for Sanderling: `names.rs` does the rest, once the whole tree is up to date.
        update.note_name_due(self.id, false);
        LocalAccessibilityDamage::empty()
    }

    pub(super) fn names(&self) -> &NameParts {
        &self.names
    }

    pub(super) fn unshown_text(&self) -> Option<&str> {
        self.unshown_text.as_deref()
    }

    pub(super) fn is_focusable(&self) -> bool {
        self.accesskit_node.supports_action(Action::Focus)
    }

    fn update_hidden(&mut self) -> LocalAccessibilityDamage {
        if self.is_kept_out || self.is_unshown {
            self.set_hidden()
        } else {
            self.clear_hidden()
        }
    }

    pub(super) fn set_name(&mut self, name: Option<&str>) {
        match name {
            Some(name) => self.set_label(name),
            None => self.clear_label(),
        };
    }

    pub(super) fn set_description(&mut self, description: Option<&str>) {
        if description == self.accesskit_node.description() {
            return;
        }
        match description {
            Some(description) => self.accesskit_node.set_description(description),
            None => self.accesskit_node.clear_description(),
        }
        self.dirty_state |= DirtyState::Updated;
    }

    /// How many rows and columns a cell takes.
    pub(super) fn spans(&self) -> (usize, usize) {
        let span = |span: Option<usize>| span.unwrap_or(1).max(1);
        (
            span(self.accesskit_node.row_span()),
            span(self.accesskit_node.column_span()),
        )
    }

    /// Changes a number, unless it is that already.
    fn set_number(
        &mut self,
        get: fn(&accesskit::Node) -> Option<usize>,
        set: fn(&mut accesskit::Node, usize),
        number: usize,
    ) {
        if get(&self.accesskit_node) != Some(number) {
            set(&mut self.accesskit_node, number);
            self.dirty_state |= DirtyState::Updated;
        }
    }

    pub(super) fn set_row(&mut self, row: usize) {
        let row = self.names.place.0.unwrap_or(row);
        self.set_number(|node| node.row_index(), |node, row| node.set_row_index(row), row);
    }

    pub(super) fn set_place_in_table(&mut self, row: usize, column: usize) {
        self.set_row(row);
        let column = self.names.place.1.unwrap_or(column);
        self.set_number(
            |node| node.column_index(),
            |node, column| node.set_column_index(column),
            column,
        );
    }

    pub(super) fn set_table_size(&mut self, rows: usize, columns: usize) {
        let (own_rows, own_columns) = self.names.sizes;
        self.set_number(
            |node| node.row_count(),
            |node, count| node.set_row_count(count),
            own_rows.unwrap_or(rows),
        );
        self.set_number(
            |node| node.column_count(),
            |node, count| node.set_column_count(count),
            own_columns.unwrap_or(columns),
        );
    }

    pub(super) fn set_place_in_list(&mut self, index: usize, count: usize) {
        if !self.names.has_own_place {
            self.set_number(
                |node| node.position_in_set(),
                |node, index| node.set_position_in_set(index),
                index,
            );
            self.set_list_size(count);
        }
    }

    pub(super) fn set_list_size(&mut self, count: usize) {
        if !self.names.has_own_place {
            self.set_number(
                |node| node.size_of_set(),
                |node, count| node.set_size_of_set(count),
                count,
            );
        }
    }

    pub(super) fn print(&self, print_tree: &mut PrintTree, tree: &AccessibilityTree) {
        let focused = if tree.focused_node_id() == Some(self.id) {
            "[focused] "
        } else {
            ""
        };
        let node_string = format!("{focused}{self:?}");

        if self.child_nodes.is_empty() {
            print_tree.add_item(node_string);
            return;
        }

        print_tree.new_level(node_string);

        for child in self.children() {
            child.borrow().print(print_tree, tree);
        }
        print_tree.end_level();
    }

    pub(super) fn clone_accesskit_node(&self) -> accesskit::Node {
        self.accesskit_node.clone()
    }

    pub(super) fn id(&self) -> NodeId {
        self.id
    }

    pub(super) fn opaque_node(&self) -> Option<OpaqueNode> {
        self.opaque_node
    }

    pub(super) fn dirty_state(&self) -> DirtyState {
        self.dirty_state
    }

    pub(super) fn add_dirty_state(&mut self, state: DirtyState) {
        self.dirty_state |= state;
    }

    pub(super) fn remove_dirty_state(&mut self, state: DirtyState) {
        self.dirty_state -= state;
    }

    pub(super) fn parent(&self) -> Option<ArcRefCell<AccessibilityNode>> {
        self.parent_node.as_ref().and_then(|weak| weak.upgrade())
    }

    pub(super) fn children(
        &self,
    ) -> impl DoubleEndedIterator<Item = &ArcRefCell<AccessibilityNode>> {
        self.child_nodes.iter()
    }

    #[cfg(test)]
    pub(super) fn set_children_for_testing(
        &mut self,
        child_ids: Vec<NodeId>,
        child_nodes: Vec<ArcRefCell<AccessibilityNode>>,
    ) {
        self.accesskit_node.set_children(child_ids);
        self.child_nodes = child_nodes;
    }

    pub(super) fn ancestors(&self) -> impl Iterator<Item = ArcRefCell<AccessibilityNode>> {
        AccessibilityNodeIterator::new(self.parent(), |node| node.parent_node.clone()?.upgrade())
    }

    pub(super) fn child_ids(&self) -> &[NodeId] {
        self.accesskit_node.children()
    }

    pub(super) fn set_scroll_offset(
        &mut self,
        offset: LayoutVector2D,
        update: &mut AccessibilityUpdate,
    ) {
        self.scroll_offset = Some(offset);
        let transform = scroll_offset_to_affine(offset);
        for child in self.children() {
            let mut child = child.borrow_mut();
            if child.is_hidden() {
                continue;
            }
            child.set_transform(transform);
            if child.dirty_state.updated() {
                update.add(&mut child);
            }
        }
    }

    pub(super) fn role(&self) -> Role {
        self.accesskit_node.role()
    }

    pub(super) fn set_role(&mut self, role: Role) -> LocalAccessibilityDamage {
        if role == self.accesskit_node.role() {
            return LocalAccessibilityDamage::empty();
        }
        self.accesskit_node.set_role(role);
        self.dirty_state |= DirtyState::Updated;
        LocalAccessibilityDamage::RoleChanged
    }

    fn label(&self) -> Option<&str> {
        self.accesskit_node.label()
    }

    fn set_label(&mut self, label: &str) -> LocalAccessibilityDamage {
        if Some(label) == self.accesskit_node.label() {
            return LocalAccessibilityDamage::empty();
        }
        self.accesskit_node.set_label(label);
        self.dirty_state |= DirtyState::Updated;
        LocalAccessibilityDamage::TextChanged
    }

    fn clear_label(&mut self) -> LocalAccessibilityDamage {
        if self.accesskit_node.label().is_none() {
            return LocalAccessibilityDamage::empty();
        }
        self.accesskit_node.clear_label();
        self.dirty_state |= DirtyState::Updated;
        LocalAccessibilityDamage::TextChanged
    }

    pub(super) fn html_tag(&self) -> Option<&str> {
        self.accesskit_node.html_tag()
    }

    fn set_html_tag(&mut self, html_tag: &str) {
        if Some(html_tag) == self.accesskit_node.html_tag() {
            return;
        }
        self.accesskit_node.set_html_tag(html_tag);
        self.dirty_state |= DirtyState::Updated;
    }

    pub(super) fn value(&self) -> Option<&str> {
        self.accesskit_node.value()
    }

    pub(super) fn set_value(&mut self, value: &str) -> LocalAccessibilityDamage {
        if Some(value) == self.accesskit_node.value() {
            return LocalAccessibilityDamage::empty();
        }
        self.accesskit_node.set_value(value);
        self.dirty_state |= DirtyState::Updated;
        LocalAccessibilityDamage::TextChanged
    }

    pub(super) fn is_hidden(&self) -> bool {
        self.accesskit_node.is_hidden()
    }

    fn set_hidden(&mut self) -> LocalAccessibilityDamage {
        if self.is_hidden() {
            return LocalAccessibilityDamage::empty();
        }
        self.accesskit_node.set_hidden();
        self.dirty_state |= DirtyState::Updated;
        LocalAccessibilityDamage::VisibilityChanged
    }

    fn clear_hidden(&mut self) -> LocalAccessibilityDamage {
        if !self.is_hidden() {
            return LocalAccessibilityDamage::empty();
        }

        self.accesskit_node.clear_hidden();
        self.dirty_state |= DirtyState::Updated;
        LocalAccessibilityDamage::VisibilityChanged
    }

    fn bounds(&self) -> Option<accesskit::Rect> {
        self.accesskit_node.bounds()
    }

    fn set_bounds(&mut self, bounds: accesskit::Rect) {
        if Some(bounds) == self.accesskit_node.bounds() {
            return;
        }
        self.accesskit_node.set_bounds(bounds);
        self.dirty_state |= DirtyState::Updated;
    }

    fn clear_bounds(&mut self) {
        if self.accesskit_node.bounds().is_none() {
            return;
        }
        self.accesskit_node.clear_bounds();
        self.dirty_state |= DirtyState::Updated;
    }

    fn set_transform(&mut self, transform: Affine) {
        // TODO(#47166): Right now a node will only ever have a single transform from a scroll
        // container, if any. Once we correctly support CSS transforms, a node may have multiple
        // transforms, which we'll need to be able to combine.
        if self.accesskit_node.transform() == Some(&transform) {
            return;
        }
        if transform == Affine::IDENTITY {
            self.clear_transform();
            return;
        }
        self.accesskit_node.set_transform(transform);
        self.dirty_state |= DirtyState::Updated;
    }

    fn clear_transform(&mut self) {
        if self.accesskit_node.transform().is_none() {
            return;
        }
        self.accesskit_node.clear_transform();
        self.dirty_state |= DirtyState::Updated;
    }

    pub(super) fn assert_integrity(&self, expected_parent: Option<WeakRefCell<AccessibilityNode>>) {
        debug_assert!(pref!(expensive_accessibility_test_assertions_enabled));

        if let Some(actual_parent) = &self.parent_node {
            let expected = expected_parent.expect("Actual parent but no expected parent");
            let expected = expected.upgrade().expect("Expected parent was dropped");
            let actual = actual_parent.upgrade().expect("Actual parent was dropped");
            assert!(actual.ptr_eq(&expected));
        } else {
            assert!(
                expected_parent.is_none(),
                "Expected parent but no actual parent"
            );
        }

        assert!(
            self.dirty_state.is_empty(),
            "{self:?} has dirty state {:?}",
            self.dirty_state
        );

        let children_ids: Vec<_> = self.children().map(|child| child.borrow().id).collect();
        assert_eq!(
            children_ids,
            self.child_ids(),
            "children() IDs didn't match child_ids() for {self:?}"
        );
    }
}

impl Debug for AccessibilityNode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.is_hidden() {
            write!(f, "[hidden] ")?;
        }
        write!(f, "{:?}: {:?}", self.id, self.role())?;

        let write_truncated = |f: &mut std::fmt::Formatter<'_>, value: &str| {
            let mut truncated = value.to_string();
            truncated.truncate(30);
            let ellipsis = if truncated.len() < value.len() {
                "…"
            } else {
                ""
            };
            let truncated = truncated.replace("\n", "↵");
            write!(f, "\"{truncated}{ellipsis}\"")
        };

        if let Some(value) = self.value() {
            write!(f, " ")?;
            write_truncated(f, value)?;
        }
        if let Some(html_tag) = self.html_tag() {
            write!(f, " (html_tag: {html_tag:?})")?;
        }
        if let Some(label) = self.label() {
            write!(f, "\nlabel: ")?;
            write_truncated(f, label)?;
        }
        if let Some(bounds) = self.bounds() {
            write!(f, "\nbounds: {bounds:?}")?;
        }
        if !self.child_ids().is_empty() {
            write!(f, "\nchildren: {:?}", self.child_ids())?;
        }
        Ok(())
    }
}

/// Whether an element in there is visible although this one is not.
fn has_visible_element(node: &ServoLayoutNode<'_>) -> bool {
    node.flat_tree_children().any(|child| {
        let Some(element) = child.as_element() else {
            return false;
        };
        let Some(_) = element.style_data() else {
            return false;
        };
        let is_visible = {
            let data = element.element_data();
            data.styles.get_primary().is_some_and(|style| {
                !style.get_display().is_none() &&
                    style.get_inherited_box().visibility == Visibility::Visible
            })
        };
        is_visible || has_visible_element(&child)
    })
}

#[expect(unsafe_code)]
fn is_invisible_text(node: &ServoLayoutNode<'_>) -> bool {
    // This only reads the style of the element around it.
    let parent = unsafe { node.dangerous_flat_tree_parent() };
    let Some(parent) = parent.and_then(|parent| parent.as_element()) else {
        return false;
    };
    parent.style_data().is_some() &&
        (parent.element_data().styles.get_primary())
            .is_some_and(|style| style.get_inherited_box().visibility != Visibility::Visible)
}

/// With one blank for several, also at the ends, where another word can follow.
fn one_line_kept_apart(text: &str) -> String {
    let line = one_line(text);
    let blank = |is_there| if is_there { " " } else { "" };
    let starts = text.starts_with(char::is_whitespace);
    let ends = !line.is_empty() && text.ends_with(char::is_whitespace);
    format!("{}{line}{}", blank(starts), blank(ends))
}

struct AccessibilityNodeIterator<I>
where
    I: Fn(&AccessibilityNode) -> Option<ArcRefCell<AccessibilityNode>>,
{
    next_value: Option<ArcRefCell<AccessibilityNode>>,
    next_fn: I,
}

impl<I> AccessibilityNodeIterator<I>
where
    I: Fn(&AccessibilityNode) -> Option<ArcRefCell<AccessibilityNode>>,
{
    fn new(next_value: Option<ArcRefCell<AccessibilityNode>>, next_fn: I) -> Self {
        AccessibilityNodeIterator {
            next_value,
            next_fn,
        }
    }
}

impl<I> Iterator for AccessibilityNodeIterator<I>
where
    I: Fn(&AccessibilityNode) -> Option<ArcRefCell<AccessibilityNode>>,
{
    type Item = ArcRefCell<AccessibilityNode>;

    fn next(&mut self) -> Option<Self::Item> {
        let next_value = self.next_value.take();
        self.next_value = next_value
            .as_ref()
            .and_then(|node| (self.next_fn)(&node.borrow()));
        next_value
    }
}

bitflags! {
    /// Damage which was caused by changes to the accessibility tree. These changes can cause other
    /// properties to need to be re-computed based on the updated values, either on the same node or
    /// on other nodes.
    #[derive(Clone, Copy, Default, Debug, Eq, PartialEq)]
    pub(super) struct LocalAccessibilityDamage: u16 {
        /// This node's children changed, and/or any node in its subtree changed.
        const SubtreeChanged = 1 << 0;
        /// This node's computed role changed.
        const RoleChanged = 1 << 1;
        /// This node's computed label or text value (for a text node) changed.
        const TextChanged = 1 << 2;
        /// This node's visibility changed.
        const VisibilityChanged = 1 << 3;
    }
}

bitflags! {
    /// Flags tracking an [`AccessibilityNode`]'s dirty state during an update. All flags which are
    /// set during the update should be unset by the end of the update.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(super) struct DirtyState : u16 {
        /// At least one descendant of this node has unresolved damage from the DOM tree.
        const DescendantHasDamage = 1 << 0;
        /// This node has unresolved damage from the DOM tree.
        const HasDamage = 1 << 1;
        /// This node's data changed, but it hasn't yet been added to the [`AccessibilityUpdate`].
        const Updated = 1 << 2;
    }
}
impl DirtyState {
    pub(super) fn updated(&self) -> bool {
        self.contains(DirtyState::Updated)
    }

    pub(super) fn descendant_has_damage(&self) -> bool {
        self.contains(DirtyState::DescendantHasDamage)
    }

    pub(super) fn propagate_descendant_has_damage(&mut self, child_dirty_state: DirtyState) {
        if child_dirty_state.self_or_descendant_has_damage() {
            self.insert(DirtyState::DescendantHasDamage)
        }
    }

    pub(super) fn self_or_descendant_has_damage(&self) -> bool {
        self.intersects(DirtyState::HasDamage | DirtyState::DescendantHasDamage)
    }
}
