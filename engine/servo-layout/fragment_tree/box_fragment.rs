/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use app_units::{Au, MAX_AU, MIN_AU};
use atomic_refcell::{AtomicRef, AtomicRefCell, AtomicRefMut};
use bitflags::bitflags;
use euclid::{Box2D, Rect};
use itertools::Itertools;
use layout_api::AxesOverflow;
use malloc_size_of_derive::MallocSizeOf;
use once_cell::race::OnceBox;
use servo_arc::Arc as ServoArc;
use servo_base::id::{AtomicOptionScrollTreeNodeId, ScrollTreeNodeId};
use servo_base::print_tree::PrintTree;
use servo_geometry::f32_rect_to_au_rect;
use style::Zero;
use style::computed_values::border_collapse::T as BorderCollapse;
use style::computed_values::isolation::T as ComputedIsolation;
use style::computed_values::mix_blend_mode::T as ComputedMixBlendMode;
use style::computed_values::overflow_x::T as ComputedOverflow;
use style::computed_values::pointer_events::T as PointerEvents;
use style::computed_values::position::T as ComputedPosition;
use style::computed_values::transform_style::T as ComputedTransformStyle;
use style::computed_values::visibility::T as Visibility;
use style::logical_geometry::{PhysicalSide, WritingMode};
use style::properties::ComputedValues;
use style::servo::selector_parser::PseudoElement;
use style::values::computed::{Contain, NativeWidget, TextDecorationLine};
use style::values::computed::basic_shape::ClipPath;
use style::values::computed::image::Image as ComputedImageLayer;
use style::values::computed::motion::OffsetPath;
use style::values::generics::box_::Perspective;
use style::values::generics::transform::{GenericRotate, GenericScale, GenericTranslate};
use style::values::specified::{WillChangeBits, box_ as stylo};

use super::{
    BaseFragment, BaseFragmentInfo, CollapsedBlockMargins, Fragment, FragmentFlags, FragmentParent,
    SyncPhysicalPointAu,
};
use crate::SharedStyle;
use crate::display_list::{ClipId, ToWebRender};
use crate::formatting_contexts::Baselines;
use crate::fragment_tree::debug::{PrintableRect, PrintableSides};
use crate::fragment_tree::{CumulativeContentRectCalculation, FragmentChildren};
use crate::geom::{
    AuOrAuto, LengthPercentageOrAuto, LogicalSides, LogicalVec2, PhysicalPoint, PhysicalRect,
    PhysicalSides, SyncPhysicalRectAu,
};
use crate::style_ext::{ComputedValuesExt, OverflowDirection, PaddingBorderMargin, is_inline_ruby};
use crate::table::SpecificTableGridInfo;
use crate::taffy::SpecificTaffyGridInfo;

bitflags! {
    /// Sanderling: lazily cached style/layout predicates for a [`BoxFragment`] packed into a
    /// single [`AtomicU32`]. Avoids repeated [`AtomicRefCell`] borrows and Stylo struct lookups
    /// across stacking context tree construction, paint traversal, and display list building.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) struct BoxStyleFlags: u32 {
        const IS_ABS_POS                  = 1 << 0;
        const IS_FIXED_POS                = 1 << 1;
        const ESTABLISHES_SC              = 1 << 2;
        const IS_STACKING_CONTAINER       = 1 << 3;
        const HAS_EFFECTIVE_TRANSFORM     = 1 << 4;
        const HAS_PERSPECTIVE             = 1 << 5;
        const EXTENDS_3D                  = 1 << 6;
        const CB_FOR_ALL                  = 1 << 7;
        const CB_FOR_ABS                  = 1 << 8;
        const HAS_NON_VIS_OVERFLOW        = 1 << 9;
        const SCROLLS_VIA_INPUT           = 1 << 10;
        const IS_INLINE_BOX               = 1 << 11;
        const IS_ATOMIC_INLINE            = 1 << 12;
        const HAS_TEXT_DECORATION         = 1 << 13;
        const HAS_OUTLINE                 = 1 << 14;
        const IS_VISIBLE                  = 1 << 15;
        const HAS_SELF_PAINT              = 1 << 16;
        const HAS_OPACITY_LT_1            = 1 << 17;
        const HAS_MIX_BLEND_MODE          = 1 << 18;
        const IN_TOP_LAYER                = 1 << 19;
        const HAS_COLLAPSED_TABLE_BORDERS = 1 << 20;
        const ESTABLISHES_SCROLL_CONTAINER = 1 << 21;
        /// Sanderling: it has `contain-intrinsic-size: auto`, also because of `content-visibility: auto`.
        const REMEMBERS_SIZE              = 1 << 22;
        const VALID                       = 1 << 31;
    }
}

/// Describes how a [`BoxFragment`] paints its background.
#[derive(Clone, MallocSizeOf)]
pub(crate) enum BackgroundMode {
    /// Draw the normal [`BoxFragment`] background as well as the extra backgrounds
    /// based on the style and positioning rectangles in this data structure.
    Extra(Vec<ExtraBackground>),
    /// Do not draw a background for this Fragment. This is used for elements like
    /// table tracks and table track groups, which rely on cells to paint their
    /// backgrounds.
    None,
    /// Draw the background normally, getting information from the Fragment style.
    Normal,
}

#[derive(Clone, MallocSizeOf)]
pub(crate) struct ExtraBackground {
    pub style: SharedStyle,
    pub rect: PhysicalRect<Au>,
}

#[derive(Clone, Debug, MallocSizeOf)]
pub(crate) enum SpecificLayoutInfo {
    Grid(Box<SpecificTaffyGridInfo>),
    TableCellWithCollapsedBorders,
    TableGridWithCollapsedBorders(Box<SpecificTableGridInfo>),
    TableWrapper,
    /// Sanderling: lines and glyphs of a formula.
    Math(Box<crate::math::MathDrawing>),
}

#[derive(Clone, MallocSizeOf)]
pub(crate) struct BlockLevelLayoutInfo {
    /// When the `clear` property is not set to `none`, it may introduce clearance.
    /// Clearance is some extra spacing that is added above the top margin,
    /// so that the element doesn't overlap earlier floats in the same BFC.
    /// The presence of clearance prevents the top margin from collapsing with
    /// earlier margins or with the bottom margin of the parent block.
    /// <https://drafts.csswg.org/css2/#clearance>
    pub clearance: Option<Au>,

    pub block_margins_collapsed_with_children: CollapsedBlockMargins,
}

#[derive(Clone, Default, MallocSizeOf)]
pub(crate) struct BoxFragmentRareData {
    /// The resolved box insets if this box is `position: sticky`. These are calculated
    /// during `StackingContextTree` construction because they rely on the size of the
    /// scroll container.
    pub(crate) resolved_sticky_insets: Option<Box<PhysicalSides<AuOrAuto>>>,

    /// Information that is specific to a layout system (e.g., grid, table, etc.).
    pub specific_layout_info: Option<SpecificLayoutInfo>,

    /// If the associated [`BoxFragment`] establishes a clip via CSS this holds the
    /// [`ClipId`] for the generated clip set during stacking context tree construction.
    pub generated_clip_id: Option<ClipId>,

    /// If the associated [`BoxFragment`] establishes a spatial node via CSS this holds the
    /// [`ScrollTreeNodeId`] for the generated node set during stacking context tree construction.
    pub generated_scroll_tree_node_id: Option<ScrollTreeNodeId>,
}

impl BoxFragmentRareData {
    /// Create a new rare data based on information given to the fragment. Ideally, We should
    /// avoid creating rare data as much as possible to reduce the memory cost.
    fn new(specific_layout_info: Option<SpecificLayoutInfo>) -> OnceBox<AtomicRefCell<Self>> {
        specific_layout_info
            .map(|info| {
                OnceBox::with_value(Box::new(AtomicRefCell::new(BoxFragmentRareData {
                    resolved_sticky_insets: None,
                    specific_layout_info: Some(info),
                    generated_clip_id: None,
                    generated_scroll_tree_node_id: None,
                })))
            })
            .unwrap_or_default()
    }
}

/// Physical padding, border, and margin expressed in [`Au`].
#[derive(Clone, Copy, Default, MallocSizeOf, PartialEq)]
pub(crate) struct PhysicalBoxSides {
    pub padding: PhysicalSides<Au>,
    pub border: PhysicalSides<Au>,
    pub margin: PhysicalSides<Au>,
}

impl PhysicalBoxSides {
    pub(crate) fn zero() -> Self {
        Self::default()
    }

    pub(crate) fn from_pbm(
        pbm: &PaddingBorderMargin,
        margin: LogicalSides<Au>,
        writing_mode: WritingMode,
    ) -> Self {
        Self::from_logical(pbm.padding, pbm.border, margin, writing_mode)
    }

    pub(crate) fn from_logical(
        padding: LogicalSides<Au>,
        border: LogicalSides<Au>,
        margin: LogicalSides<Au>,
        writing_mode: WritingMode,
    ) -> Self {
        Self {
            padding: padding.to_physical(writing_mode),
            border: border.to_physical(writing_mode),
            margin: margin.to_physical(writing_mode),
        }
    }
}

impl std::fmt::Debug for PhysicalBoxSides {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let print_sides = |prefix: &str, sides: PhysicalSides<Au>| -> Option<String> {
            let side_debug = format!("{:?}", PrintableSides(sides));
            if side_debug.is_empty() {
                return None;
            }
            Some(format!("{prefix}={side_debug}"))
        };

        write!(
            f,
            "{}",
            [
                print_sides("padding", self.padding),
                print_sides("border", self.border),
                print_sides("margin", self.margin),
            ]
            .into_iter()
            .flatten()
            .join(" "),
        )
    }
}

#[derive(MallocSizeOf)]
pub(crate) struct BoxFragment {
    pub base: BaseFragment,

    /// The style for this [`BoxFragment`].
    /// Sanderling: stored inline rather than behind an extra `Arc` (`SharedStyle`).
    pub style: AtomicRefCell<ServoArc<ComputedValues>>,

    /// Sanderling: lazily populated [`BoxStyleFlags`] bitmask (`0` until computed or after
    /// `Fragment::repair_style`).
    cached_style_flags: AtomicU32,

    pub children: Vec<Fragment>,

    /// Sanderling: the cumulative content origin of this [`BoxFragment`]'s parent in
    /// coordinates relative to the initial containing block, ignoring transforms.
    /// Populated lazily on demand in O(depth) or pre-warmed during `StackingContextTree`
    /// construction, memoized by [`Self::cumulative_origin_generation`].
    cumulative_parent_content_origin: SyncPhysicalPointAu,

    /// Sanderling: the `LayoutThread::layout_generation` for which
    /// [`Self::cumulative_parent_content_origin`] is valid (`0` = uncomputed).
    #[ignore_malloc_size_of = "Primitive atomic"]
    cumulative_origin_generation: AtomicU64,

    /// Sanderling: weak link to this fragment's parent in the `FragmentTree`
    /// (`FragmentParent::None` for root fragments).
    parent: AtomicRefCell<FragmentParent>,

    /// The physical padding, border, and margin of this [`BoxFragment`].
    sides: PhysicalBoxSides,

    /// When this [`BoxFragment`] is for content that has a baseline, this tracks
    /// the first and last baselines of that content. This is used to propagate baselines
    /// to things such as tables and inline formatting contexts.
    baselines: Baselines,

    /// The scrollable overflow of this box fragment in the same coordiante system as
    /// [`Self::content_rect`] ie a rectangle within the parent fragment's content
    /// rectangle. This does not take into account any transforms this fragment applies.
    /// This is handled when calling [`Self::scrollable_overflow_for_parent`].
    scrollable_overflow: SyncPhysicalRectAu,
    scrollable_overflow_is_up_to_date: AtomicBool,

    /// Sanderling: see [`Self::painted_area_for_parent`].
    painted_area: SyncPhysicalRectAu,
    painted_area_is_up_to_date: AtomicBool,

    pub background_mode: BackgroundMode,

    /// Rare data that not all kinds of [`BoxFragment`] would have.
    pub rare_data: OnceBox<AtomicRefCell<BoxFragmentRareData>>,

    /// Additional information for block-level boxes.
    pub block_level_layout_info: Option<Box<BlockLevelLayoutInfo>>,

    /// The containing spatial tree node of this [`BoxFragment`]. This is assigned during
    /// `StackingContextTree` construction, so isn't available before that time. This is
    /// used to for determining final viewport size and position of this node and will
    /// also be used in the future for hit testing.
    pub spatial_tree_node: AtomicOptionScrollTreeNodeId,
}

impl BoxFragment {
    pub(crate) fn new(
        base_fragment_info: BaseFragmentInfo,
        style: ServoArc<ComputedValues>,
        children: FragmentChildren,
        content_rect: PhysicalRect<Au>,
        sides: PhysicalBoxSides,
        specific_layout_info: Option<SpecificLayoutInfo>,
    ) -> Self {
        let writing_mode = style.writing_mode;
        Self::new_with_writing_mode_override(
            base_fragment_info,
            style,
            children,
            content_rect,
            sides,
            specific_layout_info,
            writing_mode,
        )
    }

    pub(crate) fn new_with_writing_mode_override(
        base_fragment_info: BaseFragmentInfo,
        style: ServoArc<ComputedValues>,
        children: FragmentChildren,
        content_rect: PhysicalRect<Au>,
        sides: PhysicalBoxSides,
        specific_layout_info: Option<SpecificLayoutInfo>,
        writing_mode: WritingMode,
    ) -> Self {
        let rare_data = BoxFragmentRareData::new(specific_layout_info);
        let children = children.into_physical_fragments(
            writing_mode,
            LogicalVec2::from_physical_size(&content_rect.size, writing_mode),
        );

        Self {
            base: BaseFragment::new(base_fragment_info, content_rect),
            style: AtomicRefCell::new(style),
            cached_style_flags: AtomicU32::new(0),
            children,
            cumulative_parent_content_origin: Default::default(),
            cumulative_origin_generation: AtomicU64::new(0),
            parent: AtomicRefCell::new(FragmentParent::None),
            sides,
            baselines: Baselines::default(),
            scrollable_overflow: Default::default(),
            scrollable_overflow_is_up_to_date: AtomicBool::new(false),
            painted_area: Default::default(),
            painted_area_is_up_to_date: AtomicBool::new(false),
            background_mode: BackgroundMode::Normal,
            rare_data,
            block_level_layout_info: None,
            spatial_tree_node: Default::default(),
        }
    }

    /// Added for Sanderling: the part of this fragment that is in one of several columns.
    /// <https://drafts.csswg.org/css-break/#break-decoration>
    pub(crate) fn piece(
        &self,
        children: Vec<Fragment>,
        content_rect: PhysicalRect<Au>,
        is_first: bool,
        is_last: bool,
    ) -> Self {
        let mut sides = self.sides;
        for sides in [&mut sides.padding, &mut sides.border, &mut sides.margin] {
            if !is_first {
                sides.top = Au(0);
            }
            if !is_last {
                sides.bottom = Au(0);
            }
        }
        let base_fragment_info = BaseFragmentInfo {
            tag: self.base.tag,
            flags: self.base.flags,
        };
        Self {
            base: BaseFragment::new(base_fragment_info, content_rect),
            style: AtomicRefCell::new(self.style().clone()),
            cached_style_flags: AtomicU32::new(0),
            children,
            cumulative_parent_content_origin: Default::default(),
            cumulative_origin_generation: AtomicU64::new(0),
            parent: AtomicRefCell::new(FragmentParent::None),
            sides,
            baselines: self.baselines,
            scrollable_overflow: Default::default(),
            scrollable_overflow_is_up_to_date: AtomicBool::new(false),
            painted_area: Default::default(),
            painted_area_is_up_to_date: AtomicBool::new(false),
            background_mode: self.background_mode.clone(),
            rare_data: Default::default(),
            block_level_layout_info: self.block_level_layout_info.clone(),
            spatial_tree_node: Default::default(),
        }
    }

    /// Sanderling: wrap this [`BoxFragment`] in an [`Arc`] and wire weak parent
    /// back-pointers on all direct child fragments for O(depth) lazy origin resolution.
    pub(crate) fn into_arc(self) -> Arc<Self> {
        let arc = Arc::new(self);
        if !arc.children.is_empty() {
            let parent = FragmentParent::Box(Arc::downgrade(&arc));
            for child in &arc.children {
                child.set_parent(&parent);
            }
        }
        arc
    }

    #[inline]
    pub(crate) fn parent(&self) -> FragmentParent {
        self.parent.borrow().clone()
    }

    #[inline]
    pub(crate) fn set_parent(&self, parent: FragmentParent) {
        *self.parent.borrow_mut() = parent;
    }

    #[inline]
    pub(crate) fn invalidate_style_flags(&self) {
        self.cached_style_flags.store(0, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn ensure_style_flags(&self) -> BoxStyleFlags {
        let raw = self.cached_style_flags.load(Ordering::Relaxed);
        if raw & BoxStyleFlags::VALID.bits() != 0 {
            return BoxStyleFlags::from_bits_retain(raw);
        }
        self.compute_and_cache_style_flags(&self.style())
    }

    #[inline]
    pub(crate) fn ensure_style_flags_with_style(&self, style: &ComputedValues) -> BoxStyleFlags {
        let raw = self.cached_style_flags.load(Ordering::Relaxed);
        if raw & BoxStyleFlags::VALID.bits() != 0 {
            return BoxStyleFlags::from_bits_retain(raw);
        }
        self.compute_and_cache_style_flags(style)
    }

    #[cold]
    #[inline(never)]
    fn compute_and_cache_style_flags(&self, style: &ComputedValues) -> BoxStyleFlags {
        let flags = self.base.flags;
        let is_root = flags.contains(FragmentFlags::IS_ROOT_ELEMENT);
        let box_style = style.get_box();
        let position = box_style.position;
        let display = box_style.display;

        let is_inline_box = ((display.is_inline_flow() || is_inline_ruby(display)) &&
            !flags.intersects(
                FragmentFlags::IS_REPLACED |
                    FragmentFlags::IS_WIDGET |
                    FragmentFlags::IS_FLEX_OR_GRID_ITEM,
            )) ||
            matches!(style.pseudo(), Some(PseudoElement::FirstLetter));

        let is_atomic_inline = matches!(
            display.outside(),
            stylo::DisplayOutside::Inline | stylo::DisplayOutside::InternalRuby
        ) &&
            !is_inline_box &&
            !flags.intersects(FragmentFlags::IS_FLEX_OR_GRID_ITEM);

        let is_transformable = !is_inline_box;
        let has_transform_style = !box_style.transform.0.is_empty() ||
            box_style.scale != GenericScale::None ||
            box_style.rotate != GenericRotate::None ||
            box_style.translate != GenericTranslate::None ||
            box_style.offset_path != OffsetPath::None;
        let has_perspective_style = box_style.perspective != Perspective::None;
        let has_transform_or_perspective_style = has_transform_style || has_perspective_style;

        let containment = style.used_containment();
        let is_contained = containment.intersects(Contain::LAYOUT | Contain::PAINT);
        let overflow = if flags.contains(FragmentFlags::PROPAGATED_OVERFLOW_TO_VIEWPORT) {
            AxesOverflow::default()
        } else {
            let mut overflow = AxesOverflow {
                x: box_style.overflow_x,
                y: box_style.overflow_y,
            };
            if flags.contains(FragmentFlags::IS_REPLACED) {
                if overflow.x != ComputedOverflow::Visible {
                    overflow.x = ComputedOverflow::Clip;
                }
                if overflow.y != ComputedOverflow::Visible {
                    overflow.y = ComputedOverflow::Clip;
                }
                overflow
            } else {
                let ignores_overflow = match display.inside() {
                    stylo::DisplayInside::Flow => is_inline_box,
                    stylo::DisplayInside::Table => {
                        !matches!(style.pseudo(), Some(PseudoElement::ServoTableGrid)) ||
                            matches!(
                                overflow.x,
                                ComputedOverflow::Auto | ComputedOverflow::Scroll
                            ) ||
                            matches!(
                                overflow.y,
                                ComputedOverflow::Auto | ComputedOverflow::Scroll
                            )
                    },
                    stylo::DisplayInside::TableColumn |
                    stylo::DisplayInside::TableColumnGroup |
                    stylo::DisplayInside::TableRow |
                    stylo::DisplayInside::TableRowGroup |
                    stylo::DisplayInside::TableHeaderGroup |
                    stylo::DisplayInside::TableFooterGroup => true,
                    _ => false,
                };
                if ignores_overflow {
                    AxesOverflow::default()
                } else {
                    overflow
                }
                .with_containment(containment)
            }
        };

        let has_non_vis_overflow =
            overflow.x != ComputedOverflow::Visible || overflow.y != ComputedOverflow::Visible;
        let establishes_scroll_container = overflow.establishes_scroll_container();
        let scrolls_via_input = matches!(
            overflow.x,
            ComputedOverflow::Scroll | ComputedOverflow::Auto
        ) || matches!(
            overflow.y,
            ComputedOverflow::Scroll | ComputedOverflow::Auto
        );

        let effects = style.get_effects();
        let has_opacity_lt_1 = effects.opacity != 1.0;
        let has_filter = !effects.filter.0.is_empty();
        let has_backdrop_filter = !effects.backdrop_filter.0.is_empty();
        let has_mix_blend_mode = effects.mix_blend_mode != ComputedMixBlendMode::Normal;
        let has_box_shadow = !effects.box_shadow.0.is_empty();

        let svg = style.get_svg();
        let has_clip_path = svg.clip_path != ClipPath::None;
        let has_mask = style.has_mask();

        let used_preserve_3d = box_style.transform_style == ComputedTransformStyle::Preserve3d &&
            matches!(overflow.x, ComputedOverflow::Visible | ComputedOverflow::Clip) &&
            matches!(overflow.y, ComputedOverflow::Visible | ComputedOverflow::Clip) &&
            effects.opacity >= 1.0 &&
            !has_filter &&
            effects.clip.is_auto() &&
            !has_clip_path &&
            !has_mask &&
            box_style.isolation != ComputedIsolation::Isolate &&
            !has_mix_blend_mode &&
            !containment.contains(Contain::PAINT) &&
            !style.has_transition_name();

        let extends_3d = is_transformable && used_preserve_3d;

        let will_change_bits = style.get_will_change().bits;
        let z_index_applies = position != ComputedPosition::Static ||
            flags.contains(FragmentFlags::IS_FLEX_OR_GRID_ITEM);
        let in_top_layer = style.in_top_layer();

        let transform_cb_or_sc = is_transformable &&
            (has_transform_or_perspective_style ||
                used_preserve_3d ||
                will_change_bits
                    .intersects(WillChangeBits::TRANSFORM | WillChangeBits::PERSPECTIVE));

        let establishes_sc = will_change_bits
            .intersects(WillChangeBits::STACKING_CONTEXT_UNCONDITIONAL | WillChangeBits::OPACITY) ||
            (z_index_applies &&
                (!style.get_position().z_index.is_auto() ||
                    will_change_bits.intersects(WillChangeBits::Z_INDEX))) ||
            matches!(position, ComputedPosition::Fixed | ComputedPosition::Sticky) ||
            transform_cb_or_sc ||
            has_opacity_lt_1 ||
            has_filter ||
            (has_backdrop_filter && !is_root) ||
            has_mix_blend_mode ||
            has_clip_path ||
            has_mask ||
            box_style.isolation == ComputedIsolation::Isolate ||
            is_root ||
            style.has_transition_name() ||
            is_contained ||
            in_top_layer;

        let is_stacking_container = !establishes_sc && position != ComputedPosition::Static;

        let cb_for_all = transform_cb_or_sc ||
            is_contained ||
            (!is_root &&
                (has_filter ||
                    has_backdrop_filter ||
                    will_change_bits.intersects(WillChangeBits::FIXPOS_CB_NON_SVG))) ||
            flags.contains(FragmentFlags::IS_REPLACED);

        let cb_for_abs = cb_for_all ||
            will_change_bits.intersects(WillChangeBits::POSITION) ||
            position != ComputedPosition::Static;

        let has_text_decoration = *style.get_text_decoration_line() != TextDecorationLine::NONE;

        let outline = style.get_outline();
        let has_outline =
            !outline.outline_style.none_or_hidden() && !outline.outline_width.0.is_zero();

        let is_visible = style.get_inherited_box().visibility == Visibility::Visible;

        let (has_collapsed_table_borders, has_any_collapsed_borders) =
            match self.specific_layout_info().as_deref() {
                Some(SpecificLayoutInfo::TableGridWithCollapsedBorders(_)) => (true, true),
                Some(SpecificLayoutInfo::TableCellWithCollapsedBorders) => (false, true),
                Some(SpecificLayoutInfo::TableWrapper) => (
                    false,
                    style.get_inherited_table().border_collapse == BorderCollapse::Collapse,
                ),
                _ => (false, false),
            };

        let has_self_paint = if flags.contains(FragmentFlags::DO_NOT_PAINT) {
            false
        } else {
            let has_non_root_bg = !is_root &&
                match &self.background_mode {
                    BackgroundMode::None => false,
                    BackgroundMode::Extra(extra) if !extra.is_empty() => true,
                    BackgroundMode::Normal | BackgroundMode::Extra(_) => {
                        let bg = style.get_background();
                        style.resolve_color(&bg.background_color).alpha > 0.0 ||
                            bg.background_image
                                .0
                                .iter()
                                .any(|layer| !matches!(layer, ComputedImageLayer::None))
                    },
                };
            (has_backdrop_filter && !is_root) ||
                has_non_root_bg ||
                box_style._servo_native_widget != NativeWidget::None ||
                has_box_shadow ||
                matches!(
                    self.specific_layout_info().as_deref(),
                    Some(SpecificLayoutInfo::Math(_))
                ) ||
                (!has_any_collapsed_borders && self.sides.border != PhysicalSides::zero()) ||
                (scrolls_via_input &&
                    style.get_inherited_ui().pointer_events != PointerEvents::None)
        };

        let mut sf = BoxStyleFlags::VALID;
        let sizes = style.get_position();
        sf.set(
            BoxStyleFlags::REMEMBERS_SIZE,
            (sizes.contain_intrinsic_width.is_auto() ||
                sizes.contain_intrinsic_height.is_auto()),
        );
        if position == ComputedPosition::Absolute {
            sf.insert(BoxStyleFlags::IS_ABS_POS);
        } else if position == ComputedPosition::Fixed {
            sf.insert(BoxStyleFlags::IS_FIXED_POS);
        }
        if establishes_sc {
            sf.insert(BoxStyleFlags::ESTABLISHES_SC);
        }
        if is_stacking_container {
            sf.insert(BoxStyleFlags::IS_STACKING_CONTAINER);
        }
        if is_transformable && has_transform_style {
            sf.insert(BoxStyleFlags::HAS_EFFECTIVE_TRANSFORM);
        }
        if is_transformable && has_perspective_style {
            sf.insert(BoxStyleFlags::HAS_PERSPECTIVE);
        }
        if extends_3d {
            sf.insert(BoxStyleFlags::EXTENDS_3D);
        }
        if cb_for_all {
            sf.insert(BoxStyleFlags::CB_FOR_ALL);
        }
        if cb_for_abs {
            sf.insert(BoxStyleFlags::CB_FOR_ABS);
        }
        if has_non_vis_overflow {
            sf.insert(BoxStyleFlags::HAS_NON_VIS_OVERFLOW);
        }
        if scrolls_via_input {
            sf.insert(BoxStyleFlags::SCROLLS_VIA_INPUT);
        }
        if establishes_scroll_container {
            sf.insert(BoxStyleFlags::ESTABLISHES_SCROLL_CONTAINER);
        }
        if is_inline_box {
            sf.insert(BoxStyleFlags::IS_INLINE_BOX);
        }
        if is_atomic_inline {
            sf.insert(BoxStyleFlags::IS_ATOMIC_INLINE);
        }
        if has_text_decoration {
            sf.insert(BoxStyleFlags::HAS_TEXT_DECORATION);
        }
        if has_outline {
            sf.insert(BoxStyleFlags::HAS_OUTLINE);
        }
        if is_visible {
            sf.insert(BoxStyleFlags::IS_VISIBLE);
        }
        if has_self_paint {
            sf.insert(BoxStyleFlags::HAS_SELF_PAINT);
        }
        if has_opacity_lt_1 {
            sf.insert(BoxStyleFlags::HAS_OPACITY_LT_1);
        }
        if has_mix_blend_mode {
            sf.insert(BoxStyleFlags::HAS_MIX_BLEND_MODE);
        }
        if in_top_layer {
            sf.insert(BoxStyleFlags::IN_TOP_LAYER);
        }
        if has_collapsed_table_borders {
            sf.insert(BoxStyleFlags::HAS_COLLAPSED_TABLE_BORDERS);
        }

        self.cached_style_flags.store(sf.bits(), Ordering::Relaxed);
        sf
    }

    pub(crate) fn with_baselines(mut self, baselines: Baselines) -> Self {
        self.baselines = baselines;
        self
    }

    pub(crate) fn style<'a>(&'a self) -> AtomicRef<'a, ServoArc<ComputedValues>> {
        self.style.borrow()
    }

    pub(crate) fn with_style(self: &Arc<Self>) -> BoxFragmentWithStyle<'_> {
        BoxFragmentWithStyle {
            box_fragment: self,
            style: self.style(),
        }
    }

    /// Get the baselines for this [`BoxFragment`] if they are compatible with the given [`WritingMode`].
    /// If they are not compatible, [`Baselines::default()`] is returned.
    pub(crate) fn baselines(&self, writing_mode: WritingMode) -> Baselines {
        let style = self.style();
        // Sanderling: <https://drafts.csswg.org/css-contain-2/#containment-layout>
        if style.used_containment().contains(Contain::LAYOUT) {
            return Baselines::default();
        }
        let mut baselines = if writing_mode.is_horizontal() == style.writing_mode.is_horizontal() {
            self.baselines
        } else {
            // If the writing mode of the container requesting baselines is not
            // compatible, ensure that the baselines established by this fragment are
            // not used.
            Baselines::default()
        };

        // From the https://drafts.csswg.org/css-align-3/#baseline-export section on "block containers":
        // > However, for legacy reasons if its baseline-source is auto (the initial
        // > value) a block-level or inline-level block container that is a scroll container
        // > always has a last baseline set, whose baselines all correspond to its block-end
        // > margin edge.
        //
        // This applies even if there is no baseline set, so we unconditionally set the value here
        // and ignore anything that is set via [`Self::with_baselines`].
        //
        // Changed for Sanderling: not to the text of an `<input>`, as in other browsers. It stands
        // on the line of the texts beside it. What is in there is clipped only as we draw it so.
        let is_text_of_input =
            self.base.flags.contains(FragmentFlags::IS_INPUT_ELEMENT) && baselines.last.is_some();
        if !is_text_of_input && style.establishes_scroll_container(self.base.flags) {
            let content_rect_size =
                LogicalVec2::from_physical_size(&self.content_rect().size, writing_mode);
            let padding = LogicalSides::from_physical(&self.sides.padding, writing_mode);
            let border = LogicalSides::from_physical(&self.sides.border, writing_mode);
            let margin = LogicalSides::from_physical(&self.sides.margin, writing_mode);
            baselines.last = Some(
                content_rect_size.block + padding.block_end + border.block_end + margin.block_end,
            )
        }
        baselines
    }

    pub(crate) fn add_extra_background(&mut self, extra_background: ExtraBackground) {
        self.invalidate_style_flags();
        match self.background_mode {
            BackgroundMode::Extra(ref mut backgrounds) => backgrounds.push(extra_background),
            _ => self.background_mode = BackgroundMode::Extra(vec![extra_background]),
        }
    }

    pub(crate) fn set_does_not_paint_background(&mut self) {
        self.invalidate_style_flags();
        self.background_mode = BackgroundMode::None;
    }

    pub(crate) fn ensure_rare_data(&self) -> AtomicRefMut<'_, BoxFragmentRareData> {
        self.rare_data.get_or_init(Default::default).borrow_mut()
    }

    pub(crate) fn specific_layout_info(&self) -> Option<AtomicRef<'_, SpecificLayoutInfo>> {
        let rare_data = self.rare_data.get()?.borrow();

        AtomicRef::filter_map(rare_data, |rare_data| {
            rare_data.specific_layout_info.as_ref()
        })
    }

    pub(crate) fn clear_stacking_context_tree_traversal_data(&self) {
        if let Some(rare_data) = self.rare_data.get() {
            let mut rare_data = rare_data.borrow_mut();
            rare_data.generated_clip_id = None;
            rare_data.generated_scroll_tree_node_id = None;
            rare_data.resolved_sticky_insets = None;
        }
    }

    pub(crate) fn resolved_sticky_insets(
        &self,
    ) -> Option<AtomicRef<'_, Box<PhysicalSides<AuOrAuto>>>> {
        let rare_data = self.rare_data.get()?.borrow();

        AtomicRef::filter_map(rare_data, |rare_data| {
            rare_data.resolved_sticky_insets.as_ref()
        })
    }

    pub(crate) fn set_resolved_sticky_insets(&self, sticky_insets: PhysicalSides<AuOrAuto>) {
        self.ensure_rare_data().resolved_sticky_insets = Some(sticky_insets.into());
    }

    pub(crate) fn generated_clip_id(&self) -> Option<ClipId> {
        self.rare_data.get()?.borrow().generated_clip_id
    }

    pub(crate) fn set_generated_clip_id(&self, generated_clip_id: ClipId) {
        self.ensure_rare_data().generated_clip_id = Some(generated_clip_id);
    }

    pub(crate) fn generated_scroll_tree_node_id(&self) -> Option<ScrollTreeNodeId> {
        self.rare_data.get()?.borrow().generated_scroll_tree_node_id
    }

    pub(crate) fn set_generated_scroll_tree_node_id(
        &self,
        generated_scroll_tree_node_id: ScrollTreeNodeId,
    ) {
        self.ensure_rare_data().generated_scroll_tree_node_id = Some(generated_scroll_tree_node_id);
    }

    pub(crate) fn with_block_level_layout_info(
        mut self,
        block_margins_collapsed_with_children: CollapsedBlockMargins,
        clearance: Option<Au>,
    ) -> Self {
        self.block_level_layout_info = Some(Box::new(BlockLevelLayoutInfo {
            block_margins_collapsed_with_children,
            clearance,
        }));
        self
    }

    /// Clear the scrollable overflow on this [`BoxFragment`]. This is called
    /// during damage propagation when a fragment is preserved, itself or one of its
    /// descendants has scrollable overflow damage.
    pub(crate) fn clear_scrollable_overflow(&self) {
        self.scrollable_overflow_is_up_to_date
            .store(false, Ordering::Release);
        self.painted_area_is_up_to_date
            .store(false, Ordering::Release);
    }

    /// Sanderling: A rectangle around this box and everything in it, in the coordinates of its
    /// containing block. What can't be scrolled to is part of it too, unlike in the scrollable
    /// overflow. Transforms and filters don't count, as they make a stacking context, which is
    /// painted by itself.
    pub(crate) fn painted_area_for_parent(&self) -> PhysicalRect<Au> {
        // It is kept relative to this box, which may be moved as a whole later on.
        let origin = self.base.rect().origin.to_vector();
        if self.painted_area_is_up_to_date.load(Ordering::Acquire) {
            return self.painted_area.get().translate(origin);
        }
        let area = self.calculate_painted_area();
        self.painted_area.set(area.translate(-origin));
        self.painted_area_is_up_to_date
            .store(true, Ordering::Release);
        area
    }

    fn calculate_painted_area(&self) -> PhysicalRect<Au> {
        let style = self.style();
        let mut area = self.border_rect();
        for shadow in style
            .get_effects()
            .box_shadow
            .0
            .iter()
            .filter(|shadow| !shadow.inset)
        {
            let reach = shadow.base.blur.px() * 2. + shadow.spread.px().max(0.);
            let reach = |distance: f32| Au::from_f32_px(distance.abs() + reach);
            area = area.union(&self.border_rect().inflate(
                reach(shadow.base.horizontal.px()),
                reach(shadow.base.vertical.px()),
            ));
        }
        let overflow = style.effective_overflow(self.base.flags);
        if overflow.x != ComputedOverflow::Visible && overflow.y != ComputedOverflow::Visible {
            return area;
        }
        let content_origin = self.content_rect().origin.to_vector();
        self.children.iter().fold(area, |area, child| {
            area.union(&child.painted_area_for_parent().translate(content_origin))
        })
    }

    #[inline]
    pub(crate) fn set_cumulative_parent_content_origin(
        &self,
        origin: PhysicalPoint<Au>,
        generation: u64,
    ) {
        self.cumulative_parent_content_origin.set(origin);
        self.cumulative_origin_generation
            .store(generation, Ordering::Release);
    }

    #[inline]
    pub(crate) fn ensure_cumulative_parent_origin(&self, generation: u64) -> PhysicalPoint<Au> {
        if self.cumulative_origin_generation.load(Ordering::Acquire) == generation {
            return self.cumulative_parent_content_origin.get();
        }
        self.compute_cumulative_parent_origin(generation)
    }

    #[cold]
    #[inline(never)]
    fn compute_cumulative_parent_origin(&self, generation: u64) -> PhysicalPoint<Au> {
        let parent = self.parent.borrow().clone();
        let origin = match parent {
            FragmentParent::None => PhysicalPoint::zero(),
            FragmentParent::Box(weak_parent) => match weak_parent.upgrade() {
                Some(parent_box) => {
                    let parent_origin = parent_box.ensure_cumulative_parent_origin(generation);
                    parent_origin + parent_box.content_rect().origin.to_vector()
                },
                None => PhysicalPoint::zero(),
            },
            FragmentParent::Positioning(weak_parent) => match weak_parent.upgrade() {
                Some(parent_pos) => {
                    let parent_origin = parent_pos.ensure_cumulative_parent_origin(generation);
                    parent_origin + parent_pos.base.rect().origin.to_vector()
                },
                None => PhysicalPoint::zero(),
            },
        };
        self.set_cumulative_parent_content_origin(origin, generation);
        origin
    }

    pub(crate) fn offset_by_cumulative_content_offset(
        &self,
        rect: &PhysicalRect<Au>,
        cumulative_content_rect_calculation: CumulativeContentRectCalculation<'_>,
    ) -> PhysicalRect<Au> {
        let origin = match cumulative_content_rect_calculation {
            CumulativeContentRectCalculation::Lazy { layout_thread } => {
                self.ensure_cumulative_parent_origin(layout_thread.layout_generation())
            },
            CumulativeContentRectCalculation::AlreadyDoneWithStackingContextTree => {
                self.cumulative_parent_content_origin.get()
            },
        };
        rect.translate(origin.to_vector())
    }

    /// Sanderling: fast-path `scrollable_overflow_for_parent` for untransformed leaf boxes
    /// without borrowing `self.style`.
    pub(crate) fn scrollable_overflow_for_parent(self: &Arc<Self>) -> PhysicalRect<Au> {
        let sf = self.ensure_style_flags();
        if self.children.is_empty() &&
            !self.base.flags.contains(FragmentFlags::IS_COLLAPSED) &&
            !sf.intersects(
                BoxStyleFlags::HAS_EFFECTIVE_TRANSFORM | BoxStyleFlags::HAS_PERSPECTIVE,
            )
        {
            return self.border_rect();
        }
        self.with_style().scrollable_overflow_for_parent()
    }

    pub(crate) fn cumulative_content_box_rect(
        &self,
        cumulative_content_rect_calculation: CumulativeContentRectCalculation<'_>,
    ) -> PhysicalRect<Au> {
        self.offset_by_cumulative_content_offset(
            &self.base.rect(),
            cumulative_content_rect_calculation,
        )
    }

    pub(crate) fn cumulative_padding_box_rect(
        &self,
        cumulative_content_rect_calculation: CumulativeContentRectCalculation<'_>,
    ) -> PhysicalRect<Au> {
        self.offset_by_cumulative_content_offset(
            &self.padding_rect(),
            cumulative_content_rect_calculation,
        )
    }

    pub(crate) fn cumulative_border_box_rect(
        &self,
        cumulative_content_rect_calculation: CumulativeContentRectCalculation<'_>,
    ) -> PhysicalRect<Au> {
        self.offset_by_cumulative_content_offset(
            &self.border_rect(),
            cumulative_content_rect_calculation,
        )
    }

    pub(crate) fn padding(&self) -> PhysicalSides<Au> {
        self.sides.padding
    }

    pub(crate) fn border(&self) -> PhysicalSides<Au> {
        self.sides.border
    }

    pub(crate) fn margin(&self) -> PhysicalSides<Au> {
        self.sides.margin
    }

    pub(crate) fn content_rect(&self) -> PhysicalRect<Au> {
        self.base.rect()
    }

    pub(crate) fn padding_rect(&self) -> PhysicalRect<Au> {
        self.content_rect().outer_rect(self.sides.padding)
    }

    pub(crate) fn border_rect(&self) -> PhysicalRect<Au> {
        self.padding_rect().outer_rect(self.sides.border)
    }

    pub(crate) fn margin_rect(&self) -> PhysicalRect<Au> {
        self.border_rect().outer_rect(self.sides.margin)
    }

    /// Sanderling: the area that this box takes up in the flow of `container`, with its margins and
    /// without `position: relative`. None if it isn't in the flow.
    pub(super) fn in_flow_margin_rect(&self, container: &BoxFragment) -> Option<PhysicalRect<Au>> {
        let flags = self.ensure_style_flags();
        if flags.intersects(BoxStyleFlags::IS_ABS_POS | BoxStyleFlags::IS_FIXED_POS) {
            return None;
        }
        let container_writing_mode = container.style().writing_mode;
        let mut margin = self.sides.margin;
        // The margins of children can be part of the margin at the end.
        if let Some(info) = &self.block_level_layout_info {
            let collapsed = &info.block_margins_collapsed_with_children;
            if !collapsed.collapsed_through {
                let end = collapsed.end.solve();
                if container_writing_mode.is_horizontal() {
                    margin.bottom = end;
                } else if container_writing_mode.is_vertical_rl() {
                    margin.left = end;
                } else {
                    margin.right = end;
                }
            }
        }
        // The margins may reach out of a box that doesn't scroll, which has no need to show them.
        if !container
            .ensure_style_flags()
            .contains(BoxStyleFlags::ESTABLISHES_SCROLL_CONTAINER)
        {
            let none = Au::zero();
            margin = PhysicalSides::new(
                margin.top.min(none),
                margin.right.min(none),
                margin.bottom.min(none),
                margin.left.min(none),
            );
        }
        let mut rect = self.border_rect().outer_rect(margin);
        // Only boxes with a `position` can have one of these.
        if flags.intersects(BoxStyleFlags::IS_STACKING_CONTAINER | BoxStyleFlags::ESTABLISHES_SC) {
            let style = self.style();
            if style.get_box().position == ComputedPosition::Relative {
                let offsets = style.physical_box_offsets();
                let size = container.content_rect().size;
                // Percentages of a height that depends on the content count as `auto`.
                let used = |offset: &LengthPercentageOrAuto<'_>, size: Option<Au>| {
                    let offset = offset.non_auto()?;
                    match size {
                        Some(size) => Some(offset.to_used_value(size)),
                        None => offset.to_length().map(Au::from),
                    }
                };
                let shift = |start: Option<Au>, end: Option<Au>, end_first: bool| match (start, end)
                {
                    (Some(_), Some(end)) if end_first => -end,
                    (Some(start), _) => start,
                    (None, Some(end)) => -end,
                    (None, None) => Au::zero(),
                };
                let direction = container_writing_mode.inline_start_physical_side();
                let block_start = container_writing_mode.block_start_physical_side();
                let starts_at = |side| direction == side || block_start == side;
                let width = Some(size.width);
                rect.origin.x -= shift(
                    used(&offsets.left, width),
                    used(&offsets.right, width),
                    starts_at(PhysicalSide::Right),
                );
                rect.origin.y -= shift(
                    used(&offsets.top, None),
                    used(&offsets.bottom, None),
                    starts_at(PhysicalSide::Bottom),
                );
            }
        }
        Some(rect)
    }

    pub(crate) fn padding_border_margin(&self) -> PhysicalSides<Au> {
        self.sides.padding + self.sides.border + self.sides.margin
    }

    pub(crate) fn is_root_element(&self) -> bool {
        self.base.flags.intersects(FragmentFlags::IS_ROOT_ELEMENT)
    }

    pub(crate) fn is_body_element_of_html_element_root(&self) -> bool {
        self.base
            .flags
            .intersects(FragmentFlags::IS_BODY_ELEMENT_OF_HTML_ELEMENT_ROOT)
    }

    pub(crate) fn print(self: &Arc<Self>, tree: &mut PrintTree, kind: &str) {
        let with_style = self.with_style();
        let content_rect = self.content_rect();

        let overflow = with_style.style().effective_overflow(self.base.flags);
        let overflow = (overflow.x != ComputedOverflow::Visible ||
            overflow.y != ComputedOverflow::Visible)
            .then(|| format!("overflow={overflow:?}"));

        let scrollable_overflow = PrintableRect(with_style.scrollable_overflow());
        let scrollable_overflow = (scrollable_overflow.0 != content_rect)
            .then(|| format!("scrollable-overflow={scrollable_overflow:?}"));

        let baselines = (self.baselines.first.is_some() || self.baselines.last.is_some())
            .then(|| format!("baselines={:?}", self.baselines));
        let sides = self.sides;
        let sides = (sides != PhysicalBoxSides::zero()).then(|| format!("{sides:?}"));
        let mut other_values = [sides, overflow, scrollable_overflow, baselines]
            .iter()
            .flatten()
            .join(" ");
        if !other_values.is_empty() {
            other_values = format!("\n{other_values}");
        }
        tree.new_level(format!("{kind} {:?} {other_values}", self.base));

        for child in &self.children {
            child.print(tree);
        }
        tree.end_level();
    }

    /// Whether or this is a flex or grid item.
    pub(crate) fn is_flex_or_grid_item(&self) -> bool {
        self.base
            .flags
            .contains(FragmentFlags::IS_FLEX_OR_GRID_ITEM)
    }

    /// Whether or this box is for replaced content.
    pub(crate) fn is_replaced(&self) -> bool {
        self.base.flags.contains(FragmentFlags::IS_REPLACED)
    }

    /// Whether this is a table wrapper box.
    /// <https://www.w3.org/TR/css-tables-3/#table-wrapper-box>
    pub(crate) fn is_table_wrapper(&self) -> bool {
        matches!(
            self.specific_layout_info().as_deref(),
            Some(SpecificLayoutInfo::TableWrapper)
        )
    }

    pub(crate) fn is_table_cell_with_collapsed_borders(&self) -> bool {
        matches!(
            self.specific_layout_info().as_deref(),
            Some(SpecificLayoutInfo::TableCellWithCollapsedBorders)
        )
    }

    pub(crate) fn spatial_tree_node(&self) -> Option<ScrollTreeNodeId> {
        self.spatial_tree_node.get()
    }

    /// Compute a physical containing block rectangle relative to the content box of this
    /// fragment for absolutely positioned boxes for which this fragment establishes a
    /// containing block.
    ///
    /// - For grid containers: the grid area rectangle.
    /// - For everything else: the padding box of the box that establishes the containing block.
    pub(crate) fn containing_block_rect_for_absolute(
        &self,
        item_style: &ComputedValues,
    ) -> PhysicalRect<Au> {
        self.grid_info()
            .map(|grid_info| {
                // Resolve the hoisted node's grid area from its own grid position styles
                // into a rectangle in `Au` units relative to the container's content box.
                grid_info.resolve_grid_area(self, item_style)
            })
            .unwrap_or_else(|| {
                // Get the padding box of this fragment relative to the content box.
                let mut padding_rect = self.padding_rect();
                padding_rect.origin -= self.content_rect().origin.to_vector();
                padding_rect
            })
    }

    pub(crate) fn grid_info(&self) -> Option<AtomicRef<'_, SpecificTaffyGridInfo>> {
        let rare_data = self.rare_data.get().map(|ref_cell| ref_cell.borrow());
        rare_data.and_then(|rare_data| {
            AtomicRef::filter_map(rare_data, |rare_data| {
                match rare_data.specific_layout_info.as_ref() {
                    Some(SpecificLayoutInfo::Grid(grid_info)) => Some(&**grid_info),
                    _ => None,
                }
            })
        })
    }
}

/// Contains `&Arc<BoxFragment>` and dereferences to it so it can mostly
/// be used in the same ways, except the `.style()` method is shadowed to use an existing
/// `atomic_refcell::AtomicRef` that lives as long as `BoxFragmentWithStyle`.
///
/// Compared to calling `BoxFragment::style()` repeatedly, this reduce the number of atomic
/// increments and decrements on `ArcRefCell`’s borrow counter.
pub(crate) struct BoxFragmentWithStyle<'a> {
    pub(crate) box_fragment: &'a Arc<BoxFragment>,
    pub(crate) style: AtomicRef<'a, ServoArc<ComputedValues>>,
}

impl std::ops::Deref for BoxFragmentWithStyle<'_> {
    type Target = Arc<BoxFragment>;

    fn deref(&self) -> &Self::Target {
        self.box_fragment
    }
}

impl<'a> BoxFragmentWithStyle<'a> {
    pub(crate) fn style(&self) -> &ServoArc<ComputedValues> {
        &self.style
    }

    /// Build the reachable-overflow clipping box for `clipping_rect` and `scrolling_direction`
    /// once so it can be reused across all child fragments.
    #[inline]
    fn unreachable_scrollable_overflow_clipping_box(
        scrolling_direction: &OverflowDirection,
        clipping_rect: PhysicalRect<Au>,
    ) -> Box2D<Au, style_traits::CSSPixel> {
        let mut clipping_box = clipping_rect.to_box2d();
        if scrolling_direction.rightward {
            clipping_box.max.x = MAX_AU;
        } else {
            clipping_box.min.x = MIN_AU;
        }

        if scrolling_direction.downward {
            clipping_box.max.y = MAX_AU;
        } else {
            clipping_box.min.y = MIN_AU;
        }
        clipping_box
    }

    #[inline]
    fn clip_to_reachable_box(
        scrollable_overflow_from_child: PhysicalRect<Au>,
        clipping_box: &Box2D<Au, style_traits::CSSPixel>,
    ) -> PhysicalRect<Au> {
        let scrollable_overflow_box = scrollable_overflow_from_child
            .to_box2d()
            .intersection_unchecked(clipping_box);

        match scrollable_overflow_box.is_negative() {
            false => scrollable_overflow_box.to_rect(),
            true => Rect::zero(),
        }
    }

    /// Sanderling: unlike [`Rect::union`], this also counts rectangles without a width or height.
    #[inline]
    fn union_with_empty(a: &PhysicalRect<Au>, b: &PhysicalRect<Au>) -> PhysicalRect<Au> {
        let (a, b) = (a.to_box2d(), b.to_box2d());
        Box2D::new(a.min.min(b.min), a.max.max(b.max)).to_rect()
    }

    /// Return the clipped scrollable overflow based on its scroll origin, determined by
    /// overflow direction. Return [`None`] if the scrollable overflow from child is wholly
    /// unreachable. For an element, the clip rect is the padding rect and for viewport,
    /// it is the initial containing block.
    pub(crate) fn clip_wholly_unreachable_scrollable_overflow(
        &self,
        scrollable_overflow_from_child: PhysicalRect<Au>,
        clipping_rect: PhysicalRect<Au>,
    ) -> PhysicalRect<Au> {
        // From <https://drafts.csswg.org/css-overflow/#unreachable-scrollable-overflow-region>:
        // > Unless otherwise adjusted (e.g. by content alignment [css-align-3]), the area
        // > beyond the scroll origin in either axis is considered the unreachable scrollable
        // > overflow region: content rendered here is not accessible to the reader, see § 2.2
        // > Scrollable Overflow. A scroll container is said to be scrolled to its scroll
        // > origin when its scroll origin coincides with the corresponding corner of its
        // > scrollport. This scroll position, the scroll origin position, usually, but not
        // > always, coincides with the initial scroll position.
        let scrolling_direction = self.style().overflow_direction();
        let clipping_box =
            Self::unreachable_scrollable_overflow_clipping_box(&scrolling_direction, clipping_rect);
        Self::clip_to_reachable_box(scrollable_overflow_from_child, &clipping_box)
    }

    pub(crate) fn scrollable_overflow_for_parent(&self) -> PhysicalRect<Au> {
        let style = self.style();
        let sf = self.ensure_style_flags_with_style(style);
        let mut overflow = self.border_rect();
        // Sanderling: with layout containment, nobody can scroll to what is outside.
        if !sf.contains(BoxStyleFlags::ESTABLISHES_SCROLL_CONTAINER) &&
            !style.used_containment().contains(Contain::LAYOUT)
        {
            // https://www.w3.org/TR/css-overflow-3/#scrollable
            // Only include the scrollable overflow of a child box if it has overflow: visible.
            let scrollable_overflow = self.scrollable_overflow();
            let bottom_right = PhysicalPoint::new(
                overflow.max_x().max(scrollable_overflow.max_x()),
                overflow.max_y().max(scrollable_overflow.max_y()),
            );

            if !sf.contains(BoxStyleFlags::HAS_NON_VIS_OVERFLOW) {
                // Sanderling: fast path when both axes are `overflow: visible`.
                overflow.origin.y = overflow.origin.y.min(scrollable_overflow.origin.y);
                overflow.size.height = bottom_right.y - overflow.origin.y;
                overflow.origin.x = overflow.origin.x.min(scrollable_overflow.origin.x);
                overflow.size.width = bottom_right.x - overflow.origin.x;
            } else {
                let overflow_style = style.effective_overflow(self.base.flags);
                if overflow_style.y == ComputedOverflow::Visible {
                    overflow.origin.y = overflow.origin.y.min(scrollable_overflow.origin.y);
                    overflow.size.height = bottom_right.y - overflow.origin.y;
                }

                if overflow_style.x == ComputedOverflow::Visible {
                    overflow.origin.x = overflow.origin.x.min(scrollable_overflow.origin.x);
                    overflow.size.width = bottom_right.x - overflow.origin.x;
                }
            }
        }

        if !sf.intersects(BoxStyleFlags::HAS_EFFECTIVE_TRANSFORM | BoxStyleFlags::HAS_PERSPECTIVE) {
            return overflow;
        }

        // <https://drafts.csswg.org/css-overflow-3/#scrollable-overflow-region>
        // > ...accounting for transforms by projecting each box onto the plane of
        // > the element that establishes its 3D rendering context. [CSS3-TRANSFORMS]
        // Both boxes and its scrollable overflow (if it is included) should be transformed accordingly.
        //
        // TODO(stevennovaryo): We are supposed to handle perspective transform and 3d
        // contexts, but it is yet to happen.
        self.calculate_transform_matrix(&self.border_rect(), None)
            .and_then(|transform| {
                transform.outer_transformed_rect(&overflow.to_webrender().to_rect())
            })
            .map(|transformed_rect| f32_rect_to_au_rect(transformed_rect).cast_unit())
            .unwrap_or(overflow)
    }

    /// Get the scrollable overflow for this [`BoxFragment`] relative to its containing
    /// block, recalculating scrollable overflow when necessary, for instance after a
    /// style change.
    pub(crate) fn scrollable_overflow(&self) -> PhysicalRect<Au> {
        if self
            .scrollable_overflow_is_up_to_date
            .load(Ordering::Acquire)
        {
            // Sanderling: it is kept relative to this box, which may be moved as a whole later on.
            let origin = self.base.rect().origin.to_vector();
            self.scrollable_overflow.get().translate(origin)
        } else {
            let rect = self.calculate_scrollable_overflow();
            let origin = self.base.rect().origin.to_vector();
            self.scrollable_overflow.set(rect.translate(-origin));
            self.scrollable_overflow_is_up_to_date
                .store(true, Ordering::Release);
            rect
        }
    }

    /// This is an implementation of:
    /// - <https://drafts.csswg.org/css-overflow-3/#scrollable>.
    /// - <https://drafts.csswg.org/cssom-view/#scrolling-area>
    fn calculate_scrollable_overflow(&self) -> PhysicalRect<Au> {
        // Fragments with `IS_COLLAPSED` (currently only table cells that are part of
        // table tracks with `visibility: collapse`) should not contribute to scrollable
        // overflow. This behavior matches Chrome, but not Firefox.
        // See https://github.com/w3c/csswg-drafts/issues/12689
        if self.base.flags.contains(FragmentFlags::IS_COLLAPSED) {
            return Rect::zero();
        }

        let physical_padding_rect = self.padding_rect();
        // Sanderling: leaf early-return avoids computing overflow direction & child folds.
        if self.children.is_empty() {
            return physical_padding_rect;
        }
        let content_origin = self.base.rect().origin.to_vector();
        let scrolling_direction = self.style().overflow_direction();
        let mut clipping_box = Self::unreachable_scrollable_overflow_clipping_box(
            &scrolling_direction,
            physical_padding_rect,
        );
        // Sanderling: an inline box never scrolls, so what is above it or before it is only out of
        // reach if it is for the box around it.
        if self
            .ensure_style_flags_with_style(self.style())
            .contains(BoxStyleFlags::IS_INLINE_BOX)
        {
            clipping_box = Box2D::new(
                PhysicalPoint::new(MIN_AU, MIN_AU),
                PhysicalPoint::new(MAX_AU, MAX_AU),
            );
        }

        // > The scrollable overflow area is the union of:
        // > * The scroll container’s own padding box.
        // > * All line boxes directly contained by the scroll container.
        // > * The border boxes of all boxes for which it is the containing block and
        // >   whose border boxes are positioned not wholly in the unreachable
        // >   scrollable overflow region, accounting for transforms by projecting
        // >   each box onto the plane of the element that establishes its 3D
        // >   rendering context.
        // > * The margin areas of grid item and flex item boxes for which the box
        // >   establishes a containing block.
        // > * The scrollable overflow areas of all of the above boxes (including zero-area
        // >   boxes and accounting for transforms as described above), provided they
        // >   themselves have overflow: visible (i.e. do not themselves trap the overflow)
        // >   and that scrollable overflow is not already clipped (e.g. by the clip property
        // >   or the contain property).
        // > * Additional padding added to the scrollable overflow rectangle as necessary
        //     to enable scroll positions that satisfy the requirements of both place-content:
        //     start and place-content: end alignment.
        //
        // TODO(mrobinson): Below we are handling the border box and the scrollable
        // overflow together, but from the specification it seems that if the border
        // box of an item is in the "wholly unreachable scrollable overflow region", but
        // its scrollable overflow is not, it should also be excluded.
        let mut scrollable_overflow =
            self.children
                .iter()
                .fold(physical_padding_rect, |acc, child| {
                    let scrollable_overflow_from_child = child
                        .scrollable_overflow_for_parent()
                        .translate(content_origin);

                    // Note that this doesn't just exclude the wholly unreachable
                    // scrollable overflow area from the rectangle, but also clips it.
                    // This makes the resulting value more like the "scroll area" rather
                    // than the "scrollable overflow."
                    let scrollable_overflow_from_child =
                        Self::clip_to_reachable_box(scrollable_overflow_from_child, &clipping_box);

                    acc.union(&scrollable_overflow_from_child)
                });

        // From <https://drafts.csswg.org/css-overflow-3/#scrollable>:
        // > Additional padding added to the scrollable overflow rectangle as necessary to
        // > enable scroll positions that satisfy the requirements of both place-content:
        // > start and place-content: end alignment.
        //
        // Whether we should include additional padding to the scrollable overflow to satisfy
        // the requirements of `place-content: start` and `place-content: end` for boxes that
        // establish scroll containers. Note: This padding is different from the CSS concept
        // of padding. See <https://github.com/w3c/csswg-drafts/issues/129>.
        //
        // TODO: For input elements, we also disable the padding in the inline direction, as we
        // do not have a way to scroll the textual input element in inline direction yet.
        let sf = self.ensure_style_flags_with_style(self.style());
        let should_include_additional_padding = sf
            .contains(BoxStyleFlags::ESTABLISHES_SCROLL_CONTAINER) &&
            !self.base.flags.intersects(FragmentFlags::IS_INPUT_ELEMENT);

        if should_include_additional_padding {
            scrollable_overflow = self.with_padding_around_children(scrollable_overflow);
        }
        scrollable_overflow
    }

    /// Sanderling: The additional padding of above, which `scrollWidth` and `scrollHeight` also
    /// have for boxes that are no scroll containers.
    fn with_padding_around_children(
        &self,
        scrollable_overflow: PhysicalRect<Au>,
    ) -> PhysicalRect<Au> {
        let content_origin = self.base.rect().origin.to_vector();
        let clipping_box = Self::unreachable_scrollable_overflow_clipping_box(
            &self.style().overflow_direction(),
            self.padding_rect(),
        );
        self.children
            .iter()
            .fold(scrollable_overflow, |acc, child| {
                let Some(padding_contribution) =
                    child.scrollable_overflow_padding_contribution_for_parent(self.box_fragment)
                else {
                    return acc;
                };

                let padding_contribution = padding_contribution
                    .translate(content_origin)
                    .outer_rect(self.sides.padding);

                // Applying padding could also cause the rectangle to overflow to
                // the wholly unreachable scrollable overflow, clipping the overflow
                // here prevents this.
                let padding_contribution = padding_contribution
                    .to_box2d()
                    .intersection_unchecked(&clipping_box);
                if padding_contribution.is_negative() {
                    return acc;
                }
                Self::union_with_empty(&acc, &padding_contribution.to_rect())
            })
    }

    /// Sanderling: What `scrollWidth` and `scrollHeight` count for boxes that are no scroll
    /// containers. As in other browsers, a child that is out of reach in one direction counts in the
    /// other one all the same there.
    pub(crate) fn scrolling_area_without_scrolling(&self) -> PhysicalRect<Au> {
        let mut area = self.scrollable_overflow();
        if self.children.is_empty() {
            return area;
        }
        let content_origin = self.base.rect().origin.to_vector();
        let clipping_box = Self::unreachable_scrollable_overflow_clipping_box(
            &self.style().overflow_direction(),
            self.padding_rect(),
        );
        for child in &self.children {
            let of_child = child.scrollable_overflow_for_parent();
            if of_child.is_empty() {
                continue;
            }
            let of_child = of_child.translate(content_origin).to_box2d();
            let of_child = Box2D::new(
                of_child.min.clamp(clipping_box.min, clipping_box.max),
                of_child.max.clamp(clipping_box.min, clipping_box.max),
            );
            area = Self::union_with_empty(&area, &of_child.to_rect());
        }
        // The children of a table are not in its padding.
        match self.style().get_box().display.inside() == stylo::DisplayInside::Table {
            true => area,
            false => self.with_padding_around_children(area),
        }
    }

    pub(crate) fn has_collapsed_borders(&self) -> bool {
        match self.specific_layout_info().as_deref() {
            Some(SpecificLayoutInfo::TableCellWithCollapsedBorders) => true,
            Some(SpecificLayoutInfo::TableGridWithCollapsedBorders(_)) => true,
            Some(SpecificLayoutInfo::TableWrapper) => {
                self.style().get_inherited_table().border_collapse == BorderCollapse::Collapse
            },
            _ => false,
        }
    }
}

/// Changed for Sanderling: see [`BoxFragmentWithStyle::clip_wholly_unreachable_scrollable_overflow`].
/// `style` is that of the scroll container.
pub(crate) fn reachable_overflow(
    style: &ComputedValues,
    scrollable_overflow_from_child: PhysicalRect<Au>,
    clipping_rect: PhysicalRect<Au>,
) -> PhysicalRect<Au> {
    // From <https://drafts.csswg.org/css-overflow/#unreachable-scrollable-overflow-region>:
    // > Unless otherwise adjusted (e.g. by content alignment [css-align-3]), the area
    // > beyond the scroll origin in either axis is considered the unreachable scrollable
    // > overflow region: content rendered here is not accessible to the reader, see § 2.2
    // > Scrollable Overflow. A scroll container is said to be scrolled to its scroll
    // > origin when its scroll origin coincides with the corresponding corner of its
    // > scrollport. This scroll position, the scroll origin position, usually, but not
    // > always, coincides with the initial scroll position.
    let scrolling_direction = style.overflow_direction();
    let clipping_box = BoxFragmentWithStyle::unreachable_scrollable_overflow_clipping_box(
        &scrolling_direction,
        clipping_rect,
    );
    BoxFragmentWithStyle::clip_to_reachable_box(scrollable_overflow_from_child, &clipping_box)
}
