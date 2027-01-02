/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: places absolutely positioned boxes next to their anchors.
//!
//! When a containing block lays out its absolutely positioned boxes, the fragments of all else in it
//! are there already. So the anchors are looked for in those fragments ([`AnchorIndex`]). From where
//! they are, a box gets a style with plain lengths and maybe a smaller containing block
//! ([`Attempt`]), and then goes through the usual layout of such boxes. If it does not fit, this is
//! done again for the next of its `position-try-fallbacks`.
//!
//! <https://drafts.csswg.org/css-anchor-position-1/>

#![expect(unsafe_code)]

use std::cell::Cell;
use std::cmp::Ordering;
use std::sync::Arc;
use std::sync::atomic::{self, AtomicBool};

use app_units::Au;
use layout_api::{LayoutElement, LayoutNode};
use malloc_size_of_derive::MallocSizeOf;
use parking_lot::Mutex;
use rustc_hash::{FxHashMap, FxHashSet};
use script::layout_dom::{ServoLayoutElement, ServoLayoutNode};
use servo_arc::Arc as ServoArc;
use servo_base::id::PipelineId;
use servo_geometry::f32_rect_to_au_rect;
use style::dom::{OpaqueNode, TElement, TNode, TShadowRoot};
use style::logical_geometry::{LogicalAxis, PhysicalAxis, PhysicalSide, WritingMode};
use style::properties::ComputedValues;
use style::properties::longhands::position::computed_value::T as Position;
use style::properties::longhands::visibility::computed_value::T as Visibility;
use style::rule_tree::CascadeLevel;
use style::selector_parser::RestyleDamage;
use style::servo::anchor_functions::{self, AnchorResolver};
use style::values::DashedIdent;
use style::values::computed::position::{
    AnchorSide, PositionAnchor, PositionAreaKeyword, PositionTryFallbacks, PositionTryOrder,
    PositionVisibility,
};
use style::values::computed::{Inset, Length, LengthPercentage, Margin, Overflow};
use style::values::generics::length::AnchorSizeKeyword;
use style::values::generics::position::{AnchorSideKeyword, TreeScoped};
use style::values::specified::align::{AlignFlags, SelfAlignment};
use style::values::specified::position::PositionAnchorKeyword;
use style::{Atom, Zero};
use style_traits::CSSPixel;
use webrender_api::ExternalScrollId;
use webrender_api::units::{LayoutTransform, LayoutVector2D};

use crate::cell::{ArcRefCell, WeakRefCell};
use crate::context::LayoutContext;
use crate::display_list::ToWebRender;
use crate::dom::{LayoutBox, NodeExt};
use crate::fragment_tree::{BoxFragment, Fragment, FragmentFlags, Tag};
use crate::geom::{PhysicalRect, PhysicalSize, PhysicalVec};
use crate::has_selector::mark_way_to;
use crate::style_ext::{ComputedValuesExt, TransformExt};

/// Whether an absolutely positioned box with this style depends on where other boxes are. This is
/// asked for each of them, so it has to be quick.
pub(crate) fn uses_anchors(style: &ComputedValues) -> bool {
    let position = style.get_position();
    !position.position_area.is_none() ||
        !matches!(
            position.position_anchor.value,
            PositionAnchorKeyword::Normal | PositionAnchorKeyword::None
        ) ||
        !position.position_try_fallbacks.value.is_none() ||
        position
            .position_visibility
            .intersects(PositionVisibility::NO_OVERFLOW) ||
        position.align_self.0.value() == AlignFlags::ANCHOR_CENTER ||
        position.justify_self.0.value() == AlignFlags::ANCHOR_CENTER ||
        anchor_functions::has_anchor_functions(style)
}

/// What a layout needs to know about the page, and what it finds out about boxes with anchors.
pub(crate) struct AnchorContext {
    pub pipeline_id: PipelineId,
    /// How far everything is scrolled, without what is not scrolled at all.
    pub scroll_offsets: FxHashMap<ExternalScrollId, LayoutVector2D>,
    /// What is in the top layer, from the bottom to the top.
    pub top_layer: Vec<OpaqueNode>,
    /// This changes when `@position-try` rules may have changed.
    pub rules_version: usize,
    /// How often the page has been shown. The option that was used at the latest of these times is
    /// kept as long as it fits, and when no option fits.
    pub shown_times: usize,
    /// Whether the latest layout had such boxes. These have to know about each change elsewhere.
    pub has_anchored_boxes: bool,
    /// See [`AnchoredBox::around_anchors`].
    pub around_anchors: Arc<FxHashSet<OpaqueNode>>,
    /// Whether one of those has another transform now.
    pub has_moved: AtomicBool,
    /// The boxes that have been laid out this time.
    pub found: Mutex<Vec<AnchoredBox>>,
}

impl AnchorContext {
    /// This is told about each element that got a new style.
    pub(crate) fn note_damage(&self, node: OpaqueNode, damage: RestyleDamage) {
        if !self.around_anchors.is_empty() &&
            damage.contains(RestyleDamage::RECALCULATE_OVERFLOW) &&
            self.around_anchors.contains(&node)
        {
            self.has_moved.store(true, atomic::Ordering::Relaxed);
        }
    }

    fn page_offset(&self) -> PhysicalVec<Au> {
        self.scroll_offset(self.pipeline_id.root_scroll_id())
    }

    fn scroll_offset(&self, id: ExternalScrollId) -> PhysicalVec<Au> {
        self.scroll_offsets
            .get(&id)
            .map_or_else(PhysicalVec::zero, |offset| {
                PhysicalVec::new(Au::from_f32_px(offset.x), Au::from_f32_px(offset.y))
            })
    }

    /// Where a box of the top layer comes in it.
    pub(crate) fn place_in_top_layer(&self, tag: Option<Tag>) -> usize {
        tag.and_then(|tag| self.top_layer.iter().position(|node| *node == tag.node))
            .unwrap_or(usize::MAX)
    }
}

/// A box that was placed with the help of anchors. This is kept until the next layout.
pub(crate) struct AnchoredBox {
    pub tag: Tag,
    /// The DOM node owns this. So if it is still there, the node is, too.
    pub slot: WeakRefCell<Option<LayoutBox>>,
    pub depends_on_scrolling: bool,
    /// The anchors and all that is around them. If one of these gets another transform, the box has
    /// to move.
    pub around_anchors: Vec<OpaqueNode>,
}

/// All boxes with anchors that the page has.
#[derive(Default)]
pub(crate) struct AnchoredBoxes {
    pub boxes: Vec<AnchoredBox>,
    pub around_anchors: Arc<FxHashSet<OpaqueNode>>,
}

impl AnchoredBoxes {
    pub(crate) fn depend_on_scrolling(&self) -> bool {
        self.boxes
            .iter()
            .any(|anchored| anchored.depends_on_scrolling)
    }

    /// Takes over what a layout has found. It may have left out boxes for which nothing has changed.
    pub(crate) fn update(&mut self, found: Vec<AnchoredBox>) {
        if self.boxes.is_empty() && found.is_empty() {
            return;
        }
        let mut seen = FxHashSet::default();
        let old = std::mem::take(&mut self.boxes);
        // A box can be laid out several times, and the last one counts.
        for anchored in found.into_iter().rev().chain(old) {
            let is_used = anchored.slot.upgrade().is_some_and(|slot| {
                slot.borrow().as_ref().is_some_and(|layout_box| {
                    layout_box
                        .with_independent_formatting_context(|context| {
                            Some(uses_anchors(context.style()))
                        })
                        .unwrap_or_default()
                })
            });
            if is_used && seen.insert(anchored.tag.to_display_list_fragment_id()) {
                self.boxes.push(anchored);
            }
        }
        self.around_anchors = Arc::new(
            self.boxes
                .iter()
                .flat_map(|anchored| anchored.around_anchors.iter().copied())
                .collect(),
        );
    }

    /// Makes the next layout place all the boxes again.
    pub(crate) fn mark_for_layout(&self) {
        for anchored in &self.boxes {
            if anchored.slot.upgrade().is_none() {
                continue;
            }
            let node = unsafe { ServoLayoutNode::from_opaque(anchored.tag.node) };
            let Some(element) = node.as_element().filter(|_| node.is_connected()) else {
                continue;
            };
            element
                .element_data_mut()
                .damage
                .insert(RestyleDamage::RELAYOUT);
            mark_way_to(unsafe { element.dangerous_style_element() });
        }
    }
}

/// What a box keeps from one layout to the next.
#[derive(Debug, Default, MallocSizeOf)]
pub(crate) struct AnchoringState {
    /// What the box was laid out with.
    pub used: Option<UsedAnchoring>,
    /// The option that was used when the page was last shown, and the one since then.
    shown_option: Option<usize>,
    latest_option: Option<usize>,
    latest_at: usize,
    #[ignore_malloc_size_of = "Small"]
    fallbacks: Option<PositionTryFallbacks>,
    styles: OptionStyles,
}

/// This is what `getComputedStyle()` is about.
#[derive(Clone, Debug, MallocSizeOf)]
pub(crate) struct UsedAnchoring {
    /// The style of the position that was chosen.
    #[conditional_malloc_size_of]
    pub option_style: ServoArc<ComputedValues>,
    /// The same with lengths instead of `anchor()`, and with what follows from `position-area`.
    #[conditional_malloc_size_of]
    pub used_style: ServoArc<ComputedValues>,
    pub containing_block: PhysicalRect<Au>,
}

impl UsedAnchoring {
    pub(crate) fn of(node: ServoLayoutNode<'_>) -> Option<Self> {
        let slot = existing_box_slot(node)?;
        let layout_box = slot.borrow();
        layout_box
            .as_ref()?
            .with_independent_formatting_context(|context| {
                context.anchoring.borrow().as_ref()?.used.clone()
            })
    }
}

/// Where the DOM keeps the box of an element or a pseudo-element.
fn existing_box_slot(node: ServoLayoutNode<'_>) -> Option<ArcRefCell<Option<LayoutBox>>> {
    let data = node.inner_layout_data()?;
    let chain = node.pseudo_element_chain();
    let Some(primary) = chain.primary else {
        return Some(data.self_box.clone());
    };
    let mut data = data.pseudo_layout_data(primary)?;
    if let Some(secondary) = chain.secondary {
        let inner = data.borrow().pseudo_layout_data(secondary)?;
        data = inner;
    }
    let slot = data.borrow().self_box.clone();
    Some(slot)
}

/// The styles that `position-try-fallbacks` lead to.
#[derive(Debug, Default, MallocSizeOf)]
struct OptionStyles {
    #[conditional_malloc_size_of]
    base: Option<ServoArc<ComputedValues>>,
    rules_version: usize,
    #[conditional_malloc_size_of]
    styles: Vec<Option<ServoArc<ComputedValues>>>,
}

/// Something that boxes can be anchored to.
struct Anchor {
    tag: Tag,
    /// The box around all its fragments, relative to the content box of the containing block, or on
    /// the page. If this is in something fixed there, then it is relative to the window.
    rect: PhysicalRect<Au>,
    /// How far this has moved by scrolling inside the containing block.
    scroll: PhysicalVec<Au>,
    scroller: Option<OpaqueNode>,
    moves_with_page: bool,
    is_visible: bool,
    /// Whether something around it is absolutely positioned. Its fragment does not have to be where
    /// the element is in the tree then.
    is_hoisted: bool,
    /// Whether it or something around it is sticky, and so moves by scrolling.
    is_sticky: bool,
}

struct NamedAnchor {
    anchor: usize,
    /// The host of the shadow tree that the name is from. None for the document.
    tree: Option<OpaqueNode>,
    /// The element whose `anchor-scope` has the name.
    scope: Option<OpaqueNode>,
}

/// Where the walk through the fragments is.
#[derive(Clone)]
struct Place {
    /// What fragments here are relative to, before `transform`.
    origin: PhysicalVec<Au>,
    transform: Option<LayoutTransform>,
    /// The part that is not cut off, after `transform`.
    clip: Option<PhysicalRect<Au>>,
    scroll: PhysicalVec<Au>,
    scroller: Option<OpaqueNode>,
    /// The part of the nearest scroll container that shows, for sticky boxes. Before `transform`.
    view: Option<PhysicalRect<Au>>,
    /// The containing block of sticky boxes, before `transform`.
    parent: Option<PhysicalRect<Au>>,
    moves_with_page: bool,
    is_hidden: bool,
    is_hoisted: bool,
    is_sticky: bool,
}

impl Place {
    /// Where a rectangle here ends up in the containing block.
    fn in_containing_block(&self, rect: PhysicalRect<Au>) -> PhysicalRect<Au> {
        let Some(transform) = &self.transform else {
            return rect;
        };
        transform
            .outer_transformed_rect(&rect.to_webrender().to_rect())
            .map_or(rect, |rect| f32_rect_to_au_rect(rect).cast_unit())
    }
}

/// The anchors in a containing block.
pub(crate) struct AnchorIndex<'a> {
    context: &'a AnchorContext,
    /// Elements that something in this containing block is anchored to without a name.
    wanted: Vec<Tag>,
    anchors: Vec<Anchor>,
    anchor_of_box: FxHashMap<u64, usize>,
    names: FxHashMap<Atom, Vec<NamedAnchor>>,
    /// The size of the window, if this is for the initial containing block.
    window: Option<PhysicalSize<Au>>,
    /// The box that is the containing block and its scrollable area, if it can be scrolled.
    scroller: Option<Scroller>,
}

/// See [`AnchorIndex::scroller`]. Both rectangles are relative to its content box.
pub(crate) struct Scroller {
    pub tag: Tag,
    pub padding_rect: PhysicalRect<Au>,
    pub scrollable_rect: PhysicalRect<Au>,
}

impl<'a> AnchorIndex<'a> {
    /// `boxes` are those that will look for anchors.
    pub(crate) fn new(
        context: &'a AnchorContext,
        window: Option<PhysicalSize<Au>>,
        scroller: Option<Scroller>,
        boxes: impl Iterator<Item = Tag>,
    ) -> Self {
        Self {
            context,
            wanted: boxes.filter_map(implicit_anchor).collect(),
            anchors: Vec::new(),
            anchor_of_box: FxHashMap::default(),
            names: FxHashMap::default(),
            window,
            scroller,
        }
    }

    /// Looks for anchors in a child of the containing block.
    pub(crate) fn add(&mut self, fragment: &Fragment) {
        let moves_with_page = self.window.is_some() &&
            fragment
                .retrieve_box_fragment()
                .is_none_or(|fragment| fragment.style().get_box().position != Position::Fixed);
        let view = self.window.map(|size| {
            let origin = if moves_with_page {
                self.context.page_offset().to_point()
            } else {
                Default::default()
            };
            PhysicalRect::new(origin, size)
        });
        let view = view.or_else(|| {
            let scroller = self.scroller.as_ref()?;
            let offset = self.context.scroll_offset(ExternalScrollId(
                scroller.tag.to_display_list_fragment_id(),
                self.context.pipeline_id.into(),
            ));
            Some(scroller.padding_rect.translate(offset))
        });
        self.visit(
            fragment,
            &Place {
                origin: PhysicalVec::zero(),
                transform: None,
                clip: None,
                scroll: PhysicalVec::zero(),
                scroller: None,
                view,
                parent: self
                    .scroller
                    .as_ref()
                    .map(|scroller| scroller.scrollable_rect),
                moves_with_page,
                is_hidden: false,
                is_hoisted: false,
                is_sticky: false,
            },
        );
    }

    fn visit(&mut self, fragment: &Fragment, place: &Place) {
        match fragment {
            Fragment::LayoutRoot(root) => {
                let fragment = root.inner_box_fragment().clone();
                self.visit_box(&fragment, place);
            },
            Fragment::Box(fragment) | Fragment::Float(fragment) => self.visit_box(fragment, place),
            Fragment::Positioning(positioning) => {
                if positioning.children.is_empty() {
                    return;
                }
                let mut place = place.clone();
                place.origin += positioning.base.rect().origin.to_vector();
                for child in &positioning.children {
                    self.visit(child, &place);
                }
            },
            Fragment::AbsoluteOrFixedPositionedPlaceholder(_) |
            Fragment::Text(_) |
            Fragment::Image(_) |
            Fragment::IFrame(_) => {},
        }
    }

    fn visit_box(&mut self, fragment: &Arc<BoxFragment>, place: &Place) {
        let style = fragment.style();
        let flags = fragment.base.flags;
        let mut place = place.clone();
        let border_rect = fragment.border_rect();

        match style.get_box().position {
            Position::Sticky => {
                place.origin += sticky_shift(fragment, &style, &place);
                place.is_sticky = true;
            },
            Position::Absolute | Position::Fixed => place.is_hoisted = true,
            _ => {},
        }
        if flags.contains(FragmentFlags::HIDDEN_FOR_ANCHORS) {
            place.is_hidden = true;
        }
        if style.has_effective_transform_or_perspective(flags) &&
            let Some(transform) = fragment.calculate_transform_matrix(&border_rect, None)
        {
            let origin = (border_rect.origin + place.origin).to_webrender();
            let transform = transform.change_basis(origin.x, origin.y, 0.);
            place.transform = Some(match &place.transform {
                Some(outer) => transform.then(outer),
                None => transform,
            });
        }

        if let Some(tag) = fragment.base.tag {
            let names = &style.get_box().anchor_name;
            if !names.value.0.is_empty() || self.wanted.contains(&tag) {
                let rect = place.in_containing_block(border_rect.translate(place.origin));
                let is_visible = !place.is_hidden &&
                    style.get_inherited_box().visibility == Visibility::Visible &&
                    place.clip.is_none_or(|clip| is_in_sight(&rect, &clip));
                self.add_anchor(tag, rect, is_visible, &place, |index, anchor| {
                    let node = unsafe { ServoLayoutNode::from_opaque(tag.node) };
                    let Some(element) = node.as_element() else {
                        return;
                    };
                    if names.value.0.is_empty() {
                        return;
                    }
                    let tree = tree_of_names(names.scope, element);
                    for name in names.value.0.iter() {
                        let scope = scope_of_name(node, &name.0, tree);
                        index
                            .names
                            .entry(name.0.clone())
                            .or_default()
                            .push(NamedAnchor {
                                anchor,
                                tree,
                                scope,
                            });
                    }
                });
            }
        }

        if fragment.children.is_empty() {
            return;
        }
        let overflow = style.effective_overflow(flags);
        let padding_rect = fragment.padding_rect().translate(place.origin);
        if overflow.x != Overflow::Visible || overflow.y != Overflow::Visible {
            let part = place.in_containing_block(padding_rect);
            place.clip = Some(match place.clip {
                // Without a common part, something far away without any size is left.
                Some(clip) => clip.intersection(&part).unwrap_or(PhysicalRect::new(
                    clip.origin - PhysicalVec::new(NOWHERE, NOWHERE),
                    PhysicalSize::zero(),
                )),
                None => part,
            });
        }
        if overflow.establishes_scroll_container() &&
            let Some(tag) = fragment.base.tag
        {
            let id = ExternalScrollId(
                tag.to_display_list_fragment_id(),
                self.context.pipeline_id.into(),
            );
            let offset = self.context.scroll_offset(id);
            place.parent = Some(
                fragment
                    .with_style()
                    .scrollable_overflow()
                    .translate(place.origin - offset),
            );
            place.origin -= offset;
            place.scroll += offset;
            place.scroller = Some(tag.node);
            place.view = Some(padding_rect);
        } else if fragment.base.tag.is_some() {
            // Not for a box that is only there because of other blocks next to its inline contents.
            place.parent = Some(fragment.content_rect().translate(place.origin));
        }
        place.origin += fragment.content_rect().origin.to_vector();
        for child in &fragment.children {
            self.visit(child, &place);
        }
    }

    fn add_anchor(
        &mut self,
        tag: Tag,
        rect: PhysicalRect<Au>,
        is_visible: bool,
        place: &Place,
        add_names: impl FnOnce(&mut Self, usize),
    ) {
        let index = self.anchors.len();
        let id = tag.to_display_list_fragment_id();
        if let Some(index) = self.anchor_of_box.get(&id) {
            // Another piece of the same box.
            let anchor = &mut self.anchors[*index];
            anchor.rect = anchor.rect.to_box2d().union(&rect.to_box2d()).to_rect();
            anchor.is_visible |= is_visible;
            return;
        }
        self.anchor_of_box.insert(id, index);
        self.anchors.push(Anchor {
            tag,
            rect,
            scroll: place.scroll,
            scroller: place.scroller,
            moves_with_page: place.moves_with_page,
            is_visible,
            is_hoisted: place.is_hoisted,
            is_sticky: place.is_sticky,
        });
        add_names(self, index);
    }

    /// The anchor with a name that an element refers to.
    /// <https://drafts.csswg.org/css-anchor-position-1/#target>
    fn find(&self, node: ServoLayoutNode<'_>, name: &Atom, scope: CascadeLevel) -> Option<&Anchor> {
        let candidates = self.names.get(name)?;
        let element = node.as_element()?;
        let mut tree = tree_of_names(scope, element);
        loop {
            let name_scope = scope_of_name(node, name, tree);
            let mut found: Option<&Anchor> = None;
            for candidate in candidates {
                if candidate.tree != tree || candidate.scope != name_scope {
                    continue;
                }
                let anchor = &self.anchors[candidate.anchor];
                let is_later = found.is_none_or(|found| {
                    !(found.is_hoisted || anchor.is_hoisted) ||
                        order_in_tree(found.tag, anchor.tag) != Ordering::Greater
                });
                if is_later {
                    found = Some(anchor);
                }
            }
            if found.is_some() {
                return found;
            }
            // From a shadow tree, names around it can be seen as well.
            let host = unsafe { ServoLayoutNode::from_opaque(tree?) }.as_element()?;
            tree = tree_around(host);
        }
    }
}

/// Farther away than anything.
const NOWHERE: Au = Au(app_units::MAX_AU.0 / 4);

/// Whether something can be seen through `clip`. If it has no size, it has to be in there.
fn is_in_sight(rect: &PhysicalRect<Au>, clip: &PhysicalRect<Au>) -> bool {
    let is_in = |start: Au, end: Au, clip_start: Au, clip_end: Au| {
        (start < clip_end && end > clip_start) ||
            (start == end && start >= clip_start && start <= clip_end)
    };
    is_in(rect.min_x(), rect.max_x(), clip.min_x(), clip.max_x()) &&
        is_in(rect.min_y(), rect.max_y(), clip.min_y(), clip.max_y())
}

/// How far a sticky box is from its place in the flow.
/// <https://drafts.csswg.org/css-position/#stickypos-insets>
fn sticky_shift(fragment: &BoxFragment, style: &ComputedValues, place: &Place) -> PhysicalVec<Au> {
    let Some(view) = place.view else {
        return PhysicalVec::zero();
    };
    let insets = style.physical_box_offsets();
    let rect = fragment.border_rect().translate(place.origin);
    let margin = fragment.margin();
    let shift = |inset_start: Option<Au>,
                 inset_end: Option<Au>,
                 view: (Au, Au),
                 rect: (Au, Au),
                 parent: Option<(Au, Au)>| {
        let mut shift = Au::zero();
        if let Some(inset) = inset_start {
            shift = (view.0 + inset - rect.0).max(Au::zero());
        }
        if shift.is_zero() &&
            let Some(inset) = inset_end
        {
            shift = (view.1 - inset - rect.1).min(Au::zero());
        }
        if let Some(parent) = parent {
            let (min, max) = (parent.0 - rect.0, parent.1 - rect.1);
            shift = shift.min(max.max(Au::zero())).max(min.min(Au::zero()));
        }
        shift
    };
    let (width, height) = (view.size.width, view.size.height);
    let parent = place.parent;
    PhysicalVec::new(
        shift(
            insets.left.non_auto().map(|left| left.to_used_value(width)),
            insets
                .right
                .non_auto()
                .map(|right| right.to_used_value(width)),
            (view.min_x(), view.max_x()),
            (rect.min_x(), rect.max_x()),
            parent.map(|parent| (parent.min_x() + margin.left, parent.max_x() - margin.right)),
        ),
        shift(
            insets.top.non_auto().map(|top| top.to_used_value(height)),
            insets
                .bottom
                .non_auto()
                .map(|bottom| bottom.to_used_value(height)),
            (view.min_y(), view.max_y()),
            (rect.min_y(), rect.max_y()),
            parent.map(|parent| (parent.min_y() + margin.top, parent.max_y() - margin.bottom)),
        ),
    )
}

/// What a box is anchored to if there is no name: the element of a pseudo-element, or what opened a
/// popover. <https://drafts.csswg.org/css-anchor-position-1/#implicit>
fn implicit_anchor(tag: Tag) -> Option<Tag> {
    if let Some(pseudo_element_chain) = tag.pseudo_element_chain.without_innermost() {
        return Some(Tag {
            node: tag.node,
            pseudo_element_chain,
        });
    }
    unsafe { ServoLayoutNode::from_opaque(tag.node) }
        .as_element()?
        .popover_trigger()
        .map(Tag::from)
}

/// The host of the shadow tree that an element is in.
pub(crate) fn tree_around(element: ServoLayoutElement<'_>) -> Option<OpaqueNode> {
    let element = unsafe { element.dangerous_style_element() };
    let host = element.containing_shadow()?.host();
    Some(host.as_node().opaque())
}

/// The host of the shadow tree whose styles gave a name to an element.
fn tree_of_names(level: CascadeLevel, element: ServoLayoutElement<'_>) -> Option<OpaqueNode> {
    let element = unsafe { element.dangerous_style_element() };
    let host = level.get_shadow_root_for_scoped(element)?.host();
    Some(host.as_node().opaque())
}

/// The nearest element around `node`, or itself, that keeps a name to what is inside of it.
/// <https://drafts.csswg.org/css-anchor-position-1/#anchor-scope>
fn scope_of_name(
    node: ServoLayoutNode<'_>,
    name: &Atom,
    tree: Option<OpaqueNode>,
) -> Option<OpaqueNode> {
    let mut around = Some(node);
    while let Some(node) = around {
        let element = node.as_element()?;
        if element.style_data().is_some() &&
            let Some(style) = element.element_data().styles.get_primary()
        {
            let scope = &style.get_box().anchor_scope;
            if scope.value.contains(name) && tree_of_names(scope.scope, element) == tree {
                return Some(node.opaque());
            }
        }
        around = unsafe { node.dangerous_flat_tree_parent() };
    }
    None
}

/// Which of two elements comes first.
fn order_in_tree(first: Tag, second: Tag) -> Ordering {
    let ancestors = |tag: Tag| {
        let mut nodes = Vec::new();
        let mut node = Some(unsafe { ServoLayoutNode::from_opaque(tag.node) });
        while let Some(current) = node {
            nodes.push(current);
            node = unsafe { current.dangerous_flat_tree_parent() };
        }
        nodes.reverse();
        nodes
    };
    let (first, second) = (ancestors(first), ancestors(second));
    let common = first
        .iter()
        .zip(&second)
        .take_while(|(first, second)| first.opaque() == second.opaque())
        .count();
    match (first.get(common), second.get(common)) {
        (Some(first_child), Some(second_child)) if common > 0 => {
            for child in first[common - 1].flat_tree_children() {
                if child.opaque() == first_child.opaque() {
                    return Ordering::Less;
                }
                if child.opaque() == second_child.opaque() {
                    return Ordering::Greater;
                }
            }
            Ordering::Equal
        },
        (first, second) => first.is_some().cmp(&second.is_some()),
    }
}

/// The containing block that a box would have without anchors.
pub(crate) struct OriginalContainingBlock {
    pub rect: PhysicalRect<Au>,
    /// All that can be scrolled to, if this is a scroll container. Boxes with an anchor can be
    /// anywhere in it. <https://drafts.csswg.org/css-position-4/#scrollable-containing-block>
    pub scrollable_rect: PhysicalRect<Au>,
    /// What boxes that do not fit next to their anchor are kept in.
    pub limits: PhysicalRect<Au>,
    pub writing_mode: WritingMode,
}

/// How a box is laid out in one of the positions that it can have.
pub(crate) struct Attempt {
    option_style: ServoArc<ComputedValues>,
    pub style: ServoArc<ComputedValues>,
    /// The containing block. With `position-area`, this is only a part of the original one.
    pub containing_block: PhysicalRect<Au>,
    /// Boxes that are aligned to an anchor are kept in this if they can be.
    pub limits: PhysicalRect<Au>,
    /// The centre of the anchor, for the axes that have `anchor-center`.
    pub center: [Option<Au>; 2],
    /// Whether the box is not shown, and whether that is so if it does not fit.
    pub is_hidden: bool,
    pub is_hidden_without_space: bool,
    /// Whether the box did fit into the space for it.
    pub fits: Cell<bool>,
    space: PhysicalSize<Au>,
    depends_on_scrolling: bool,
}

/// An absolutely positioned box that has anchors or several possible positions.
pub(crate) struct BoxToPlace<'a> {
    context: &'a LayoutContext<'a>,
    index: &'a AnchorIndex<'a>,
    tag: Tag,
    node: ServoLayoutNode<'a>,
    base_style: ServoArc<ComputedValues>,
    is_fixed: bool,
    containing_block: OriginalContainingBlock,
    around_anchors: Mutex<Vec<OpaqueNode>>,
}

impl<'a> BoxToPlace<'a> {
    pub(crate) fn new(
        context: &'a LayoutContext<'a>,
        index: &'a AnchorIndex<'a>,
        tag: Tag,
        base_style: ServoArc<ComputedValues>,
        containing_block: OriginalContainingBlock,
    ) -> Self {
        Self {
            context,
            index,
            tag,
            node: unsafe { ServoLayoutNode::from_opaque(tag.node) },
            is_fixed: base_style.get_box().position == Position::Fixed,
            base_style,
            containing_block,
            around_anchors: Mutex::default(),
        }
    }

    /// Lays the box out in the first position that has enough space for it, and remembers that.
    /// <https://drafts.csswg.org/css-anchor-position-1/#fallback-apply>
    pub(crate) fn place<T>(
        &self,
        state: &mut AnchoringState,
        mut lay_out: impl FnMut(&Attempt) -> T,
    ) -> T {
        let position = self.base_style.get_position();
        let fallbacks = &position.position_try_fallbacks;
        let options = 1 + fallbacks.value.0.len();
        if state.fallbacks.as_ref() != Some(fallbacks) {
            state.fallbacks = Some(fallbacks.clone());
            state.shown_option = None;
            state.latest_option = None;
        }
        if let Some(option) = state.latest_option.filter(|option| *option > 0) &&
            state.styles.rules_version != self.context.anchoring.rules_version
        {
            // If `@position-try` says something else now, it is not the same option any more.
            let old_style = state.styles.styles.get(option - 1).cloned().flatten();
            let new_style = self.style_of_option(&mut state.styles, option - 1);
            let is_same = old_style.zip(new_style).is_some_and(|(old, new)| {
                old.get_position() == new.get_position() && old.get_margin() == new.get_margin()
            });
            if !is_same {
                state.shown_option = None;
                state.latest_option = None;
            }
        }
        if state.latest_at != self.context.anchoring.shown_times {
            state.latest_at = self.context.anchoring.shown_times;
            state.shown_option = state.latest_option;
        }

        let mut attempts: Vec<Option<Attempt>> = (0..options).map(|_| None).collect();
        let mut order: Vec<usize> = (0..options).collect();
        if options > 1 && !position.position_try_order.is_normal() {
            for option in 0..options {
                attempts[option] = self.attempt(state, option);
            }
            let is_horizontal = self.containing_block.writing_mode.is_horizontal();
            let by_width = match position.position_try_order {
                PositionTryOrder::MostWidth => true,
                PositionTryOrder::MostHeight => false,
                PositionTryOrder::MostInlineSize => is_horizontal,
                _ => !is_horizontal,
            };
            // This keeps the order of those with the same size.
            order.sort_by_key(|option| {
                attempts[*option].as_ref().map(|attempt| -match by_width {
                    true => attempt.space.width,
                    false => attempt.space.height,
                })
            });
        }

        if let Some(shown) = state.shown_option &&
            let Some(place) = order.iter().position(|option| *option == shown)
        {
            order[..=place].rotate_right(1);
        }

        let mut used: Option<(usize, T)> = None;
        let mut has_fitting = false;
        for option in &order {
            if attempts[*option].is_none() {
                attempts[*option] = self.attempt(state, *option);
            }
            let Some(attempt) = &attempts[*option] else {
                continue;
            };
            used = Some((*option, lay_out(attempt)));
            if options == 1 || attempt.fits.get() {
                has_fitting = true;
                break;
            }
        }
        if has_fitting {
            state.latest_option = used.as_ref().map(|(option, _)| *option);
        } else {
            let option = state
                .shown_option
                .filter(|option| attempts.get(*option).is_some_and(Option::is_some))
                .unwrap_or(0);
            if used.as_ref().is_none_or(|(used, _)| *used != option) {
                let attempt = attempts[option]
                    .as_ref()
                    .expect("The first one is always there");
                used = Some((option, lay_out(attempt)));
            }
        }
        let (option, result) = used.expect("There is at least one option");
        state.used = attempts[option].as_ref().map(|attempt| UsedAnchoring {
            option_style: attempt.option_style.clone(),
            used_style: attempt.style.clone(),
            containing_block: attempt.containing_block,
        });

        let depends_on_scrolling = attempts
            .iter()
            .flatten()
            .any(|attempt| attempt.depends_on_scrolling);
        if let Some(slot) = self.slot() {
            self.context.anchoring.found.lock().push(AnchoredBox {
                tag: self.tag,
                slot,
                depends_on_scrolling,
                around_anchors: std::mem::take(&mut *self.around_anchors.lock()),
            });
        }
        result
    }

    fn slot(&self) -> Option<WeakRefCell<Option<LayoutBox>>> {
        let mut node = self.node;
        let chain = self.tag.pseudo_element_chain;
        for pseudo in [chain.primary, chain.secondary].into_iter().flatten() {
            node = node.with_pseudo(pseudo)?;
        }
        Some(existing_box_slot(node)?.downgrade())
    }

    /// Gets ready for the option with this number. The first one is the style of the box itself.
    fn attempt(&self, state: &mut AnchoringState, option: usize) -> Option<Attempt> {
        if option == 0 {
            return Some(self.attempt_with(&self.base_style));
        }
        let style = self.style_of_option(&mut state.styles, option - 1)?;
        Some(self.attempt_with(&style))
    }

    fn style_of_option(
        &self,
        cache: &mut OptionStyles,
        index: usize,
    ) -> Option<ServoArc<ComputedValues>> {
        let is_current = cache.rules_version == self.context.anchoring.rules_version &&
            cache
                .base
                .as_ref()
                .is_some_and(|base| ServoArc::ptr_eq(base, &self.base_style));
        if !is_current {
            *cache = OptionStyles {
                base: Some(self.base_style.clone()),
                rules_version: self.context.anchoring.rules_version,
                styles: Vec::new(),
            };
        }
        let fallbacks = &self.base_style.get_position().position_try_fallbacks;
        while cache.styles.len() <= index {
            let element = unsafe { self.node.as_element()?.dangerous_style_element() };
            let context = &self.context.style_context;
            cache.styles.push(context.stylist.resolve_position_try(
                &self.base_style,
                &context.guards,
                fallbacks.scope,
                element,
                &fallbacks.value.0[cache.styles.len()],
            ));
        }
        cache.styles[index].clone()
    }

    /// The anchor that `position-anchor` gives.
    fn default_anchor(&self, anchor: &PositionAnchor, has_area: bool) -> Option<&'a Anchor> {
        match &anchor.value {
            PositionAnchorKeyword::Ident(name) => self.find(&name.0, anchor.scope),
            PositionAnchorKeyword::Auto => self.implicit_anchor(),
            PositionAnchorKeyword::Normal if has_area => self.implicit_anchor(),
            PositionAnchorKeyword::Normal | PositionAnchorKeyword::None => None,
        }
    }

    fn implicit_anchor(&self) -> Option<&'a Anchor> {
        let tag = implicit_anchor(self.tag)?;
        let index = self
            .index
            .anchor_of_box
            .get(&tag.to_display_list_fragment_id())?;
        Some(self.note_use(&self.index.anchors[*index]))
    }

    fn find(&self, name: &Atom, scope: CascadeLevel) -> Option<&'a Anchor> {
        let anchor = self.index.find(self.node, name, scope)?;
        Some(self.note_use(anchor))
    }

    fn note_use(&self, anchor: &'a Anchor) -> &'a Anchor {
        let mut around_anchors = self.around_anchors.lock();
        let mut node = Some(unsafe { ServoLayoutNode::from_opaque(anchor.tag.node) });
        while let Some(current) = node {
            if around_anchors.contains(&current.opaque()) {
                break;
            }
            around_anchors.push(current.opaque());
            node = unsafe { current.dangerous_flat_tree_parent() };
        }
        anchor
    }

    /// Where an anchor is for this box. Scrolling only counts for the default anchor and for those
    /// that are scrolled together with it.
    /// <https://drafts.csswg.org/css-anchor-position-1/#scroll>
    fn rect_of(&self, anchor: &Anchor, default: Option<&Anchor>) -> PhysicalRect<Au> {
        let counts_scrolling = default.is_some_and(|default| {
            default.scroller == anchor.scroller && default.moves_with_page == anchor.moves_with_page
        });
        if !counts_scrolling {
            return anchor.rect.translate(anchor.scroll);
        }
        if self.index.window.is_none() || anchor.moves_with_page != self.is_fixed {
            return anchor.rect;
        }
        let page_offset = self.index.context.page_offset();
        match self.is_fixed {
            true => anchor.rect.translate(-page_offset),
            false => anchor.rect.translate(page_offset),
        }
    }

    /// What a box is kept in if it can be. It can leave the page on the sides that the page can be
    /// scrolled to, as it can be seen there.
    fn limits(&self, original: PhysicalRect<Au>) -> PhysicalRect<Au> {
        let limits = original.union(&self.containing_block.limits);
        if self.index.window.is_none() {
            return limits;
        }
        let page = self.containing_block.scrollable_rect;
        let window = self.containing_block.rect;
        let mut limits = limits.to_box2d();
        if !self.is_fixed || page.size.width > window.size.width {
            match self.containing_block.writing_mode.is_bidi_ltr() {
                true => limits.max.x += NOWHERE,
                false => limits.min.x -= NOWHERE,
            }
        }
        if !self.is_fixed || page.size.height > window.size.height {
            limits.max.y += NOWHERE;
        }
        limits.to_rect()
    }

    fn attempt_with(&self, style: &ServoArc<ComputedValues>) -> Attempt {
        let position = style.get_position();
        let area = &position.position_area;
        let writing_mode = self.containing_block.writing_mode;
        let is_horizontal = writing_mode.is_horizontal();
        let default_anchor = self.default_anchor(&position.position_anchor, !area.is_none());
        let default_rect = default_anchor.map(|anchor| self.rect_of(anchor, default_anchor));

        let original = match default_anchor {
            Some(_) if !self.is_fixed => self.containing_block.scrollable_rect,
            _ => self.containing_block.rect,
        };
        let limits = self.limits(original);
        let mut containing_block = original;
        let option_style = style;
        let mut style: ComputedValues = (**style).clone();

        // With an area, the box is aligned towards the anchor.
        let mut area_in_axes = None;
        if let Some(anchor) = default_rect.filter(|_| !area.is_none()) {
            let area = area.to_physical(writing_mode, self.base_style.writing_mode);
            containing_block = part_of_grid(&original, &anchor, area.first, area.second);
            area_in_axes = Some(match is_horizontal {
                true => (area.first, area.second),
                false => (area.second, area.first),
            });
        }

        let resolver = Resolver {
            place: self,
            default_anchor,
            containing_block,
            self_writing_mode: self.base_style.writing_mode,
            has_no_default: Cell::new(false),
            depends_on_scrolling: Cell::new(false),
        };
        if anchor_functions::position_has_anchor_functions(style.get_position()) {
            anchor_functions::resolve_position(style.mutate_position(), &resolver);
        }
        if anchor_functions::margin_has_anchor_functions(style.get_margin()) {
            anchor_functions::resolve_margins(style.mutate_margin(), &resolver);
        }

        if let Some((inline, block)) = area_in_axes {
            // If only one side has an inset, the box goes there and stays there.
            let insets = style.box_offsets(writing_mode);
            let towards_inset =
                |start_is_auto: bool, end_is_auto: bool| match (start_is_auto, end_is_auto) {
                    (false, true) => Some(AlignFlags::START | AlignFlags::UNSAFE),
                    (true, false) => Some(AlignFlags::END | AlignFlags::UNSAFE),
                    _ => None,
                };
            let inline_alignment =
                towards_inset(insets.inline_start.is_auto(), insets.inline_end.is_auto())
                    .or_else(|| inline.to_self_alignment(LogicalAxis::Inline, &writing_mode));
            let block_alignment =
                towards_inset(insets.block_start.is_auto(), insets.block_end.is_auto())
                    .or_else(|| block.to_self_alignment(LogicalAxis::Block, &writing_mode));
            let position = style.mutate_position();
            set_normal_alignment(&mut position.justify_self, inline_alignment);
            set_normal_alignment(&mut position.align_self, block_alignment);
        }

        // In these axes, there is something to be aligned to, and nothing is left to be automatic.
        let has_area = area_in_axes.is_some();
        let mut center = [None, None];
        let position = style.get_position();
        let is_centered =
            |alignment: &SelfAlignment| alignment.0.value() == AlignFlags::ANCHOR_CENTER;
        let (x_alignment, y_alignment) = match is_horizontal {
            true => (&position.justify_self, &position.align_self),
            false => (&position.align_self, &position.justify_self),
        };
        let is_centered_x = is_centered(x_alignment);
        let is_centered_y = is_centered(y_alignment);
        let no_inset = |inset: &mut Inset| {
            if matches!(inset, Inset::Auto) {
                *inset = Inset::LengthPercentage(LengthPercentage::zero());
            }
        };
        let has_anchor = default_rect.is_some();
        if has_anchor && (has_area || is_centered_x) {
            let position = style.mutate_position();
            no_inset(&mut position.left);
            no_inset(&mut position.right);
        }
        if has_anchor && (has_area || is_centered_y) {
            let position = style.mutate_position();
            no_inset(&mut position.top);
            no_inset(&mut position.bottom);
        }
        if let Some(anchor) = default_rect {
            if is_centered_x {
                center[0] = Some(anchor.min_x() + anchor.size.width / 2);
            }
            if is_centered_y {
                center[1] = Some(anchor.min_y() + anchor.size.height / 2);
            }
            let no_margin = |margin: &mut Margin| {
                if matches!(margin, Margin::Auto) {
                    *margin = Margin::LengthPercentage(LengthPercentage::zero());
                }
            };
            if has_area || is_centered_x {
                let margin = style.mutate_margin();
                no_margin(&mut margin.margin_left);
                no_margin(&mut margin.margin_right);
            }
            if has_area || is_centered_y {
                let margin = style.mutate_margin();
                no_margin(&mut margin.margin_top);
                no_margin(&mut margin.margin_bottom);
            }
        }

        let insets = style.physical_box_offsets();
        let size = containing_block.size;
        let left_over = |length: Au, start: Option<Au>, end: Option<Au>| {
            length - start.unwrap_or_default() - end.unwrap_or_default()
        };
        let space = PhysicalSize::new(
            left_over(
                size.width,
                insets
                    .left
                    .non_auto()
                    .map(|left| left.to_used_value(size.width)),
                insets
                    .right
                    .non_auto()
                    .map(|right| right.to_used_value(size.width)),
            ),
            left_over(
                size.height,
                insets
                    .top
                    .non_auto()
                    .map(|top| top.to_used_value(size.height)),
                insets
                    .bottom
                    .non_auto()
                    .map(|bottom| bottom.to_used_value(size.height)),
            ),
        );

        let visibility = &self.base_style.get_position().position_visibility;
        let is_hidden = (visibility.intersects(PositionVisibility::ANCHOR_VISIBLE) &&
            default_anchor.is_some_and(|anchor| !anchor.is_visible)) ||
            (visibility.intersects(PositionVisibility::ANCHOR_VALID) &&
                default_anchor.is_none() &&
                (!area.is_none() ||
                    is_centered_x ||
                    is_centered_y ||
                    resolver.has_no_default.get()));

        Attempt {
            option_style: option_style.clone(),
            style: ServoArc::new(style),
            containing_block,
            limits,
            center,
            is_hidden,
            is_hidden_without_space: visibility.intersects(PositionVisibility::NO_OVERFLOW),
            fits: Cell::new(true),
            space,
            depends_on_scrolling: resolver.depends_on_scrolling.get() ||
                default_anchor.is_some_and(|anchor| self.moves_by_scrolling(anchor)),
        }
    }

    /// Whether an anchor is at another place for this box after something was scrolled.
    fn moves_by_scrolling(&self, anchor: &Anchor) -> bool {
        anchor.scroller.is_some() ||
            anchor.is_sticky ||
            (self.index.window.is_some() && anchor.moves_with_page == self.is_fixed)
    }
}

fn set_normal_alignment(alignment: &mut SelfAlignment, normal: Option<AlignFlags>) {
    if let Some(normal) = normal &&
        matches!(alignment.0.value(), AlignFlags::NORMAL | AlignFlags::AUTO)
    {
        *alignment = SelfAlignment(normal | alignment.0.flags());
    }
}

/// The part of the containing block that `position-area` selects.
/// <https://drafts.csswg.org/css-anchor-position-1/#resolving-spans>
fn part_of_grid(
    containing_block: &PhysicalRect<Au>,
    anchor: &PhysicalRect<Au>,
    x: PositionAreaKeyword,
    y: PositionAreaKeyword,
) -> PhysicalRect<Au> {
    let part = |keyword: PositionAreaKeyword, outer: (Au, Au), inner: (Au, Au)| {
        let tracks = keyword.track().map_or(0b111, |track| track as u8);
        let start = match tracks {
            _ if tracks & 0b001 != 0 => outer.0.min(inner.0),
            _ if tracks & 0b010 != 0 => inner.0,
            _ => inner.1,
        };
        let end = match tracks {
            _ if tracks & 0b100 != 0 => outer.1.max(inner.1),
            _ if tracks & 0b010 != 0 => inner.1,
            _ => inner.0,
        };
        (start, end)
    };
    let (left, right) = part(
        x,
        (containing_block.min_x(), containing_block.max_x()),
        (anchor.min_x(), anchor.max_x()),
    );
    let (top, bottom) = part(
        y,
        (containing_block.min_y(), containing_block.max_y()),
        (anchor.min_y(), anchor.max_y()),
    );
    PhysicalRect::new(
        euclid::Point2D::<Au, CSSPixel>::new(left, top),
        PhysicalSize::new(right - left, bottom - top),
    )
}

/// Turns `anchor()` and `anchor-size()` into lengths.
struct Resolver<'a, 'b> {
    place: &'b BoxToPlace<'a>,
    default_anchor: Option<&'a Anchor>,
    containing_block: PhysicalRect<Au>,
    self_writing_mode: WritingMode,
    /// Whether it asks for the default anchor, and there is none.
    has_no_default: Cell<bool>,
    depends_on_scrolling: Cell<bool>,
}

impl Resolver<'_, '_> {
    fn rect(&self, name: &TreeScoped<DashedIdent>) -> Option<PhysicalRect<Au>> {
        let anchor = match name.value.is_empty() {
            true => self.default_anchor,
            false => self.place.find(&name.value.0, name.scope),
        };
        let Some(anchor) = anchor else {
            if name.value.is_empty() {
                self.has_no_default.set(true);
            }
            return None;
        };
        if self.place.moves_by_scrolling(anchor) {
            self.depends_on_scrolling.set(true);
        }
        Some(self.place.rect_of(anchor, self.default_anchor))
    }
}

impl AnchorResolver for Resolver<'_, '_> {
    fn anchor(
        &self,
        name: &TreeScoped<DashedIdent>,
        side: &AnchorSide,
        property_side: PhysicalSide,
    ) -> Option<Length> {
        let rect = self.rect(name)?;
        let axis_start_and_end = |writing_mode: WritingMode| {
            let is_vertical = matches!(property_side, PhysicalSide::Top | PhysicalSide::Bottom);
            match is_vertical == writing_mode.is_horizontal() {
                true => (
                    writing_mode.block_start_physical_side(),
                    writing_mode.block_end_physical_side(),
                ),
                false => (
                    writing_mode.inline_start_physical_side(),
                    writing_mode.inline_end_physical_side(),
                ),
            }
        };
        let (start, end) = axis_start_and_end(self.place.containing_block.writing_mode);
        let (self_start, self_end) = axis_start_and_end(self.self_writing_mode);

        let (keyword, percentage) = side.keyword_and_percentage();
        let side = match keyword {
            AnchorSideKeyword::Inside => property_side,
            AnchorSideKeyword::Outside => property_side.opposite_side(),
            AnchorSideKeyword::Top => PhysicalSide::Top,
            AnchorSideKeyword::Right => PhysicalSide::Right,
            AnchorSideKeyword::Bottom => PhysicalSide::Bottom,
            AnchorSideKeyword::Left => PhysicalSide::Left,
            AnchorSideKeyword::Start | AnchorSideKeyword::Center => start,
            AnchorSideKeyword::End => end,
            AnchorSideKeyword::SelfStart => self_start,
            AnchorSideKeyword::SelfEnd => self_end,
        };
        let edge_of = |rect: &PhysicalRect<Au>, side: PhysicalSide| match side {
            PhysicalSide::Top => rect.min_y(),
            PhysicalSide::Right => rect.max_x(),
            PhysicalSide::Bottom => rect.max_y(),
            PhysicalSide::Left => rect.min_x(),
        };
        let from = edge_of(&rect, side);
        let to = edge_of(&rect, side.opposite_side());
        let place = from + (to - from).scale_by(percentage.0);
        let edge = edge_of(&self.containing_block, property_side);
        let inset = match property_side {
            PhysicalSide::Top | PhysicalSide::Left => place - edge,
            PhysicalSide::Right | PhysicalSide::Bottom => edge - place,
        };
        Some(Length::new(inset.to_f32_px()))
    }

    fn anchor_size(
        &self,
        name: &TreeScoped<DashedIdent>,
        size: AnchorSizeKeyword,
        property_axis: PhysicalAxis,
    ) -> Option<Length> {
        let rect = self.rect(name)?;
        let containing_block_is_horizontal =
            self.place.containing_block.writing_mode.is_horizontal();
        let self_is_horizontal = self.self_writing_mode.is_horizontal();
        let is_width = match size {
            AnchorSizeKeyword::None => property_axis == PhysicalAxis::Horizontal,
            AnchorSizeKeyword::Width => true,
            AnchorSizeKeyword::Height => false,
            AnchorSizeKeyword::Inline => containing_block_is_horizontal,
            AnchorSizeKeyword::Block => !containing_block_is_horizontal,
            AnchorSizeKeyword::SelfInline => self_is_horizontal,
            AnchorSizeKeyword::SelfBlock => !self_is_horizontal,
        };
        let size = match is_width {
            true => rect.size.width,
            false => rect.size.height,
        };
        Some(Length::new(size.to_f32_px()))
    }
}
