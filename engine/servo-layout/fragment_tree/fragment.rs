/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Weak};

use app_units::{Au, MAX_AU};
use atomic_refcell::AtomicRef;
use euclid::{Point2D, Rect, Size2D};
use fonts::{FontMetrics, FontRef, ShapedTextSlice};
use layout_api::{BoxAreaType, MediaFrameColor};
use malloc_size_of_derive::MallocSizeOf;
use servo_arc::Arc as ServoArc;
use servo_base::cross_process_instant::CrossProcessInstant;
use servo_base::id::{PipelineId, ScrollTreeNodeId};
use servo_base::print_tree::PrintTree;
use servo_base::text::Utf32CodeUnits;
use servo_url::ServoUrl;
use style::Zero;
use style::logical_geometry::WritingMode;
use style::properties::ComputedValues;
use style_traits::CSSPixel;
use webrender_api::{FontInstanceKey, ImageKey};

use super::{
    BaseFragment, BoxFragment, BoxStyleFlags, HoistedSharedFragment, PositioningFragment, Tag,
};
use crate::SharedStyle;
use crate::cell::{ArcRefCell, RefOrAtomicRef};
use crate::flow::inline::EmphasisMark;
use crate::flow::inline::text_run::SharedTextRunData;
use crate::fragment_tree::FragmentStatus;
use crate::geom::{
    LogicalRect, LogicalSides, LogicalVec2, PhysicalPoint, PhysicalRect, PhysicalSize,
};
use crate::layout_impl::LayoutThread;

/// Sanderling: a `PhysicalPoint<Au>` with shared interior mutability via relaxed atomics,
/// mirroring [`crate::geom::SyncPhysicalRectAu`] while storing only the 8-byte origin.
#[derive(Default, MallocSizeOf)]
pub(crate) struct SyncPhysicalPointAu {
    x: AtomicI32,
    y: AtomicI32,
}

impl SyncPhysicalPointAu {
    #[inline]
    pub(crate) fn get(&self) -> PhysicalPoint<Au> {
        PhysicalPoint::new(
            Au(self.x.load(Ordering::Relaxed)),
            Au(self.y.load(Ordering::Relaxed)),
        )
    }

    #[inline]
    pub(crate) fn set(&self, point: PhysicalPoint<Au>) {
        self.x.store(point.x.0, Ordering::Relaxed);
        self.y.store(point.y.0, Ordering::Relaxed);
    }
}

/// Sanderling: weak parent back-pointer on [`BoxFragment`] and [`PositioningFragment`]
/// enabling O(depth) lazy calculation of cumulative parent content origins on demand.
#[derive(Clone, Default, MallocSizeOf)]
pub(crate) enum FragmentParent {
    #[default]
    None,
    Box(Weak<BoxFragment>),
    Positioning(Weak<PositioningFragment>),
}

#[derive(Clone, MallocSizeOf)]
pub(crate) enum Fragment {
    LayoutRoot(LayoutRootFragment),
    Box(#[conditional_malloc_size_of] Arc<BoxFragment>),
    /// Floating content. A floated fragment is very similar to a normal
    /// [BoxFragment] but it isn't positioned using normal in block flow
    /// positioning rules (margin collapse, etc). Instead, they are laid
    /// out by the [crate::flow::float::SequentialLayoutState] of their
    /// float containing block formatting context.
    Float(#[conditional_malloc_size_of] Arc<BoxFragment>),
    Positioning(#[conditional_malloc_size_of] Arc<PositioningFragment>),
    /// Absolute and fixed position fragments are hoisted up so that they are children of the
    /// BoxFragment that establishes their containing blocks, so that they can be laid out properly.
    /// When this happens an `AbsoluteOrFixedPositionedPlaceholder` fragment is left at the original
    /// tree position. This allows these hoisted fragments to be painted with regard to their
    /// original tree order during stacking context tree / display list construction.
    AbsoluteOrFixedPositionedPlaceholder(ArcRefCell<HoistedSharedFragment>),
    Text(#[conditional_malloc_size_of] Arc<TextFragment>),
    Image(#[conditional_malloc_size_of] Arc<ImageFragment>),
    IFrame(#[conditional_malloc_size_of] Arc<IFrameFragment>),
}

/// A combination of a [`Fragment`] and its logical rectangle, which is used to keep
/// a list of fragment children in order to later convert their logical rectangle
/// into a physical rectangle when the size of the parent fragment is known.
pub(crate) type FragmentAndLogicalRect = WithLogicalRect<Fragment>;

#[derive(Clone, MallocSizeOf)]
pub(crate) struct WithLogicalRect<T> {
    pub fragment: T,
    /// The logical rectangle of the fragment relative to its parent's box. This logical rectangle
    /// will be converted into a physical one, and the Fragment's `content_rect` will be updated
    /// once the parent box's final size is known.
    pub logical_rect: LogicalRect<Au>,
}

impl<T> WithLogicalRect<T> {
    pub(crate) fn new(fragment: T, logical_rect: LogicalRect<Au>) -> Self {
        Self {
            fragment,
            logical_rect,
        }
    }

    pub(crate) fn map_fragment<U>(self, f: impl Fn(T) -> U) -> WithLogicalRect<U> {
        WithLogicalRect {
            fragment: f(self.fragment),
            logical_rect: self.logical_rect,
        }
    }
}

#[derive(Clone, MallocSizeOf)]
pub(crate) struct CollapsedBlockMargins {
    pub collapsed_through: bool,
    pub start: CollapsedMargin,
    pub end: CollapsedMargin,
}

#[derive(Clone, Copy, Debug, MallocSizeOf)]
pub(crate) struct CollapsedMargin {
    max_positive: Au,
    min_negative: Au,
}

#[derive(Clone, MallocSizeOf)]
pub(crate) struct LayoutRootFragment {
    pub fragment: ArcRefCell<HoistedSharedFragment>,
}

impl LayoutRootFragment {
    /// Sanderling: wrap an in-flow [`BoxFragment`] in a [`LayoutRootFragment`] so it can be
    /// speculatively re-laid out and swapped in-place without rebuilding ancestor fragments.
    pub(crate) fn new_in_flow(box_fragment: Arc<BoxFragment>) -> Self {
        Self {
            fragment: ArcRefCell::new(HoistedSharedFragment {
                fragment: Some(Fragment::Box(box_fragment)),
                original_static_position_rect: Default::default(),
            }),
        }
    }

    pub(crate) fn inner(&self) -> AtomicRef<'_, Fragment> {
        AtomicRef::map(self.fragment.borrow(), |fragment| {
            fragment
                .fragment
                .as_ref()
                .expect("Should never create LayoutRoot without a Fragment")
        })
    }

    pub(crate) fn inner_box_fragment(&self) -> AtomicRef<'_, Arc<BoxFragment>> {
        AtomicRef::map(self.inner(), |fragment| match fragment {
            Fragment::Box(box_fragment) => box_fragment,
            _ => unreachable!("Layout root should always contain box fragment"),
        })
    }
}

#[derive(MallocSizeOf)]
pub(crate) struct TextFragment {
    pub base: BaseFragment,
    #[conditional_malloc_size_of]
    pub run_data: Arc<SharedTextRunData>,
    #[conditional_malloc_size_of]
    pub font_metrics: Arc<FontMetrics>,
    pub font_key: FontInstanceKey,
    /// Sanderling: for text that a background shows through.
    #[ignore_malloc_size_of = "Measured in the font context"]
    pub font: FontRef,
    #[conditional_malloc_size_of]
    pub glyphs: Vec<Arc<ShapedTextSlice>>,
    /// Extra space to add for each justification opportunity.
    pub justification_adjustment: Au,
    /// The range of characters this [`TextFragment`] represents within the text of its
    /// original DOM node (modified by text transformation).
    pub character_range_in_dom_node: Range<Utf32CodeUnits>,
    /// Sanderling: whether this is vertical text with letters that stand upright.
    pub is_upright: bool,

    /// Whether or not this [`TextFragment`] is an empty fragment added for the
    /// benefit of placing a text cursor on an otherwise empty editable line.
    pub is_empty_for_text_cursor: bool,
    /// Sanderling: the marks of `text-emphasis`.
    #[conditional_malloc_size_of]
    pub emphasis: Option<Arc<EmphasisMark>>,
    /// Sanderling: whether this is in a script whose letters fill squares. Lines below such text
    /// go through the letters.
    pub is_east_asian: bool,
}

#[derive(MallocSizeOf)]
pub(crate) struct ImageFragment {
    pub base: BaseFragment,
    pub style: SharedStyle,
    /// The style to use for the selection overlay if this [`ImageFragment`] is
    /// selected.
    pub selected_style: SharedStyle,
    pub clip: PhysicalRect<Au>,
    /// Sanderling: where the image goes if not into the fragment's own area. This is for an inline
    /// `<svg>` that shows something outside of its box. It is in the same space as `clip`.
    pub drawn_area: Option<PhysicalRect<Au>>,
    pub image_key: Option<ImageKey>,
    /// Sanderling: for the frames of a video, see [`MediaFrameColor`].
    pub color: Option<MediaFrameColor>,
    pub showing_broken_image_icon: bool,
    pub url: Option<ServoUrl>,
    pub load_time: Option<CrossProcessInstant>,
    /// The intrinsic (natural) width of the image, if known.
    pub natural_width: Option<Au>,
    /// The intrinsic (natural) height of the image, if known.
    pub natural_height: Option<Au>,
    /// Whether or not this image is selected.
    #[conditional_malloc_size_of]
    pub selected: Arc<AtomicBool>,
}

#[derive(MallocSizeOf)]
pub(crate) struct IFrameFragment {
    pub base: BaseFragment,
    pub style: SharedStyle,
    pub pipeline_id: PipelineId,
}

impl Fragment {
    pub fn base(&self) -> Option<RefOrAtomicRef<'_, BaseFragment>> {
        Some(match self {
            Fragment::LayoutRoot(fragment) => RefOrAtomicRef::AtomicRef(AtomicRef::map(
                fragment.inner_box_fragment(),
                |box_fragment| &box_fragment.base,
            )),
            Fragment::Box(fragment) => RefOrAtomicRef::Ref(&fragment.base),
            Fragment::Text(fragment) => RefOrAtomicRef::Ref(&fragment.base),
            Fragment::AbsoluteOrFixedPositionedPlaceholder(_) => return None,
            Fragment::Positioning(fragment) => RefOrAtomicRef::Ref(&fragment.base),
            Fragment::Image(fragment) => RefOrAtomicRef::Ref(&fragment.base),
            Fragment::IFrame(fragment) => RefOrAtomicRef::Ref(&fragment.base),
            Fragment::Float(fragment) => RefOrAtomicRef::Ref(&fragment.base),
        })
    }

    /// Sanderling: wire the weak parent link on child fragments that participate in
    /// cumulative parent content origin resolution. Ignores placeholders because hoisted
    /// abspos boxes live in their containing block's `children` (or `root_fragments`).
    pub(crate) fn set_parent(&self, parent: &FragmentParent) {
        match self {
            Fragment::LayoutRoot(layout_root_fragment) => {
                layout_root_fragment.inner().set_parent(parent);
            },
            Fragment::Box(box_fragment) | Fragment::Float(box_fragment) => {
                box_fragment.set_parent(parent.clone());
            },
            Fragment::Positioning(positioning_fragment) => {
                positioning_fragment.set_parent(parent.clone());
            },
            Fragment::AbsoluteOrFixedPositionedPlaceholder(..) |
            Fragment::Text(..) |
            Fragment::Image(..) |
            Fragment::IFrame(..) => {},
        }
    }

    pub fn tag(&self) -> Option<Tag> {
        self.base().and_then(|base| base.tag)
    }

    pub fn print(&self, tree: &mut PrintTree) {
        match self {
            Fragment::LayoutRoot(layout_root_fragment) => layout_root_fragment.inner().print(tree),
            Fragment::Box(fragment) => fragment.print(tree, "Box"),
            Fragment::Float(fragment) => fragment.print(tree, "Float"),
            Fragment::AbsoluteOrFixedPositionedPlaceholder(_) => {
                tree.add_item("AbsoluteOrFixedPositioned".to_string());
            },
            Fragment::Positioning(fragment) => fragment.print(tree),
            Fragment::Text(fragment) => fragment.print(tree),
            Fragment::Image(fragment) => fragment.print(tree),
            Fragment::IFrame(fragment) => fragment.print(tree),
        }
    }

    /// Changed for Sanderling: relative to the padding box, which says how far the box scrolls. In
    /// Servo, it is relative to the page, and nobody uses that.
    pub(crate) fn scrolling_area(&self) -> PhysicalRect<Au> {
        self.retrieve_box_fragment().map_or_else(
            || self.scrollable_overflow_for_parent(),
            |box_fragment| {
                let with_style = box_fragment.with_style();
                // Changed for Sanderling: a bit more for boxes that don't scroll.
                let flags = box_fragment.ensure_style_flags();
                let mut area = match flags.intersects(
                    BoxStyleFlags::ESTABLISHES_SCROLL_CONTAINER | BoxStyleFlags::IS_INLINE_BOX,
                ) {
                    true => with_style.scrollable_overflow(),
                    false => with_style.scrolling_area_without_scrolling(),
                };
                area.origin -= box_fragment.padding_rect().origin.to_vector();
                area
            },
        )
    }

    /// Clear the scrollable overflow on this [`Fragment`]. This is called during damage
    /// propagation when a fragment is preserved, itself or one of its descendants has
    /// scrollable overflow damage.
    pub(crate) fn clear_scrollable_overflow(&self) {
        match self {
            Fragment::LayoutRoot(fragment) => {
                fragment.inner_box_fragment().clear_scrollable_overflow()
            },
            Fragment::Box(fragment) | Fragment::Float(fragment) => {
                fragment.clear_scrollable_overflow()
            },
            Fragment::Positioning(fragment) => fragment.clear_scrollable_overflow(),
            _ => {},
        }
    }

    pub(crate) fn scrollable_overflow_for_parent(&self) -> PhysicalRect<Au> {
        match self {
            Fragment::LayoutRoot(layout_root) => {
                layout_root.inner().scrollable_overflow_for_parent()
            },
            Fragment::Box(fragment) | Fragment::Float(fragment) => {
                fragment.scrollable_overflow_for_parent()
            },
            Fragment::Positioning(fragment) => fragment.scrollable_overflow_for_parent(),
            Fragment::Text(fragment) => fragment.scrollable_overflow_for_parent(),
            Fragment::AbsoluteOrFixedPositionedPlaceholder(_) |
            Fragment::Image(..) |
            Fragment::IFrame(..) => self.base().map(|base| base.rect()).unwrap_or_default(),
        }
    }

    /// Sanderling: see [`BoxFragment::painted_area_for_parent`].
    pub(crate) fn painted_area_for_parent(&self) -> PhysicalRect<Au> {
        match self {
            Fragment::LayoutRoot(layout_root) => layout_root.inner().painted_area_for_parent(),
            Fragment::Box(fragment) | Fragment::Float(fragment) => {
                fragment.painted_area_for_parent()
            },
            Fragment::Positioning(fragment) => fragment.painted_area_for_parent(),
            Fragment::Text(fragment) => {
                let rect = fragment.base.rect();
                fragment
                    .style()
                    .get_inherited_text()
                    .text_shadow
                    .0
                    .iter()
                    .fold(rect, |area, shadow| {
                        let reach =
                            |distance: f32| Au::from_f32_px(distance.abs() + shadow.blur.px() * 2.);
                        area.union(
                            &rect.inflate(
                                reach(shadow.horizontal.px()),
                                reach(shadow.vertical.px()),
                            ),
                        )
                    })
            },
            // The painter has to know of all frames, wherever they are.
            Fragment::IFrame(..) => {
                const FAR: Au = Au(MAX_AU.0 / 4);
                PhysicalRect::new(
                    PhysicalPoint::new(-FAR, -FAR),
                    PhysicalSize::new(FAR * 2, FAR * 2),
                )
            },
            Fragment::Image(..) => self.base().map(|base| base.rect()).unwrap_or_default(),
            // What this stands for is painted by itself.
            Fragment::AbsoluteOrFixedPositionedPlaceholder(_) => PhysicalRect::zero(),
        }
    }

    fn set_rect(&self, rect: PhysicalRect<Au>) {
        if let Some(base) = self.base() {
            base.set_rect(rect);
        }
    }

    /// From <https://drafts.csswg.org/css-overflow-3/#scrollable>:
    /// > This padding represents, within the scrollable overflow rectangle, the box’s own padding
    /// > so that when its content is scrolled to its end, there is padding between the edge of its
    /// > in-flow (or floated) content and the border edge of the box. It typically ends up being
    /// > exactly the same size as the box’s own padding, except in a few cases—​such as when an
    /// > out-of-flow positioned element, or the visible overflow of a descendent, has already
    /// > increased the size of the scrollable overflow rectangle outside the conceptual “content
    /// > edge” of the scroll container’s content.
    pub(crate) fn scrollable_overflow_padding_contribution_for_parent(
        &self,
        container: &BoxFragment,
    ) -> Option<PhysicalRect<Au>> {
        match self {
            // Absolutely positioned elements do not affect scrollable overflow for parents.
            Fragment::Box(fragment) | Fragment::Float(fragment) => {
                fragment.in_flow_margin_rect(container)
            },
            // Sanderling: in-flow layout roots contribute to their parent's scrollable
            // overflow padding just like `Fragment::Box`, while abspos/fixed layout roots
            // do not.
            Fragment::LayoutRoot(layout_root) => {
                layout_root.inner_box_fragment().in_flow_margin_rect(container)
            },
            // Sanderling: what is on a line can be longer than the line.
            Fragment::Positioning(fragment) => {
                let rect = fragment.base.rect();
                let origin = rect.origin.to_vector();
                let is_horizontal = container.style().writing_mode.is_horizontal();
                let mut area = rect.to_box2d();
                for child in &fragment.children {
                    let of_child = match child {
                        Fragment::Text(text) => Some(text.scrollable_overflow_for_parent()),
                        _ => child.scrollable_overflow_padding_contribution_for_parent(container),
                    };
                    let Some(of_child) = of_child.map(|area| area.translate(origin).to_box2d())
                    else {
                        continue;
                    };
                    // The height of the line stays. Less than a pixel comes from rounding.
                    let much = Au::from_px(1);
                    if is_horizontal && area.min.x - of_child.min.x >= much {
                        area.min.x = of_child.min.x;
                    }
                    if is_horizontal && of_child.max.x - area.max.x >= much {
                        area.max.x = of_child.max.x;
                    }
                    if !is_horizontal && area.min.y - of_child.min.y >= much {
                        area.min.y = of_child.min.y;
                    }
                    if !is_horizontal && of_child.max.y - area.max.y >= much {
                        area.max.y = of_child.max.y;
                    }
                }
                Some(area.to_rect())
            },
            Fragment::AbsoluteOrFixedPositionedPlaceholder(_) => None,
            Fragment::Text(..) | Fragment::Image(..) | Fragment::IFrame(..) => {
                Some(self.base()?.rect())
            },
        }
    }

    pub(crate) fn cumulative_box_area_rect(
        &self,
        area: BoxAreaType,
        cumulative_content_rect_calculation: CumulativeContentRectCalculation<'_>,
    ) -> Option<PhysicalRect<Au>> {
        match self {
            Fragment::LayoutRoot(layout_root_fragment) => layout_root_fragment
                .inner()
                .cumulative_box_area_rect(area, cumulative_content_rect_calculation),
            Fragment::Box(fragment) | Fragment::Float(fragment) => Some(match area {
                BoxAreaType::Content => {
                    fragment.cumulative_content_box_rect(cumulative_content_rect_calculation)
                },
                BoxAreaType::Padding => {
                    fragment.cumulative_padding_box_rect(cumulative_content_rect_calculation)
                },
                BoxAreaType::Border => {
                    fragment.cumulative_border_box_rect(cumulative_content_rect_calculation)
                },
            }),
            Fragment::Positioning(fragment) => Some(fragment.offset_by_containing_block(
                &fragment.base.rect(),
                cumulative_content_rect_calculation,
            )),
            Fragment::Text(_) |
            Fragment::AbsoluteOrFixedPositionedPlaceholder(_) |
            Fragment::Image(_) |
            Fragment::IFrame(_) => None,
        }
    }

    pub(crate) fn client_rect(&self) -> Rect<i32, CSSPixel> {
        let Some(fragment) = self.retrieve_box_fragment() else {
            return Rect::zero();
        };

        // https://drafts.csswg.org/cssom-view/#dom-element-clienttop
        // " If the element has no associated CSS layout box or if the
        //   CSS layout box is inline, return zero." For this check we
        // also explicitly ignore the list item portion of the display
        // style.
        if fragment
            .ensure_style_flags()
            .contains(BoxStyleFlags::IS_INLINE_BOX)
        {
            return Rect::zero();
        }

        let rect = if fragment.is_table_wrapper() {
            // For tables the border actually belongs to the table grid box,
            // so we need to include it in the dimension of the table wrapper box.
            let mut rect = fragment.border_rect();
            rect.origin = PhysicalPoint::zero();
            rect
        } else {
            let mut rect = fragment.padding_rect();
            rect.origin = PhysicalPoint::new(fragment.border().left, fragment.border().top);
            rect
        };

        let rect = Rect::new(
            Point2D::new(rect.origin.x.to_f32_px(), rect.origin.y.to_f32_px()),
            Size2D::new(rect.size.width.to_f32_px(), rect.size.height.to_f32_px()),
        );
        rect.round().to_i32()
    }

    pub(crate) fn children(&self) -> Option<RefOrAtomicRef<'_, Vec<Fragment>>> {
        match self {
            Fragment::LayoutRoot(fragment) => Some(RefOrAtomicRef::AtomicRef(AtomicRef::map(
                fragment.inner_box_fragment(),
                |fragment| &fragment.children,
            ))),
            Fragment::Box(fragment) | Fragment::Float(fragment) => {
                Some(RefOrAtomicRef::Ref(&fragment.children))
            },
            Fragment::Positioning(fragment) => Some(RefOrAtomicRef::Ref(&fragment.children)),
            _ => None,
        }
    }

    pub(crate) fn repair_style(&self, new_style: &ServoArc<ComputedValues>) {
        if let Some(base) = self.base() {
            base.set_status(FragmentStatus::StyleChanged);
        }

        // Sanderling: BoxFragment and PositioningFragment store their style inline, and
        // BoxFragment also maintains lazily cached style flags that must be invalidated.
        match self {
            Fragment::LayoutRoot(fragment) => {
                let inner_box_fragment = fragment.inner_box_fragment();
                *inner_box_fragment.style.borrow_mut() = new_style.clone();
                inner_box_fragment.invalidate_style_flags();
            },
            Fragment::Box(fragment) | Fragment::Float(fragment) => {
                *fragment.style.borrow_mut() = new_style.clone();
                fragment.invalidate_style_flags();
            },
            Fragment::Text(fragment) => {
                *fragment.run_data.inline_styles.style.borrow_mut() = new_style.clone();
            },
            Fragment::AbsoluteOrFixedPositionedPlaceholder(_) => {},
            Fragment::Positioning(fragment) => {
                *fragment.style.borrow_mut() = new_style.clone();
            },
            Fragment::Image(fragment) => {
                *fragment.style.borrow_mut() = new_style.clone();
            },
            Fragment::IFrame(fragment) => {
                *fragment.style.borrow_mut() = new_style.clone();
            },
        }
    }

    pub(crate) fn retrieve_box_fragment(&self) -> Option<RefOrAtomicRef<'_, Arc<BoxFragment>>> {
        match self {
            Fragment::LayoutRoot(layout_root_fragment) => Some(RefOrAtomicRef::AtomicRef(
                layout_root_fragment.inner_box_fragment(),
            )),
            Fragment::Box(box_fragment) | Fragment::Float(box_fragment) => {
                Some(RefOrAtomicRef::Ref(box_fragment))
            },
            _ => None,
        }
    }

    pub(crate) fn is_box_fragment(&self, box_fragment: &BoxFragment) -> bool {
        self.retrieve_box_fragment()
            .is_some_and(|this_box_fragment| std::ptr::eq(&**this_box_fragment, box_fragment))
    }

    pub(crate) fn spatial_tree_node(&self) -> Option<ScrollTreeNodeId> {
        if let Fragment::Positioning(positioning_fragment) = self {
            return positioning_fragment.spatial_tree_node.get();
        };
        self.retrieve_box_fragment()?.spatial_tree_node()
    }
}

impl TextFragment {
    pub(crate) fn style<'a>(&'a self) -> AtomicRef<'a, ServoArc<ComputedValues>> {
        self.run_data.inline_styles.style.borrow()
    }

    pub(crate) fn selected_style<'a>(&'a self) -> AtomicRef<'a, ServoArc<ComputedValues>> {
        self.run_data.inline_styles.selected.borrow()
    }

    pub fn print(&self, tree: &mut PrintTree) {
        tree.add_item(format!(
            "Text {:?} num_glyphs={}",
            self.base,
            self.glyphs
                .iter()
                .map(|shaped_text_slice| shaped_text_slice.glyph_count())
                .sum::<usize>(),
        ));
    }

    /// Sanderling: Whether this ends at the given offset because its line is broken there or the
    /// font changes, so that the text goes on in another fragment.
    pub(crate) fn ends_before_more_text_at(&self, offset: Utf32CodeUnits) -> bool {
        let start = self.run_data.character_range_in_ifc_text.start;
        if self.character_range_in_dom_node.end != offset ||
            self.character_range_in_dom_node.start == offset ||
            start + offset >= self.run_data.character_range_in_ifc_text.end
        {
            return false;
        }
        self.run_data.text_content.get().is_some_and(|text| {
            text.chars()
                .nth((start + offset).0 as usize)
                .is_some_and(|character| character != '\n')
        })
    }

    /// Sanderling: Where a part of the text starts and ends, from the left edge of this fragment.
    /// The offsets are those of [`Self::character_range_in_dom_node`]. `None` if no part of the
    /// range is in this fragment.
    pub(crate) fn advances_of(&self, range: &Range<Utf32CodeUnits>) -> Option<(Au, Au)> {
        let own_range = &self.character_range_in_dom_node;
        if range.start > own_range.end ||
            range.end < own_range.start ||
            (range.start != range.end &&
                (range.start == own_range.end || range.end == own_range.start))
        {
            return None;
        }
        let mut character = own_range.start;
        let mut advance = Au::zero();
        let mut start = None;
        for glyph in self.glyphs.iter().flat_map(|slice| slice.glyphs()) {
            if character >= range.start {
                start = start.or(Some(advance));
            }
            if character >= range.end {
                break;
            }
            character += glyph.character_count();
            advance += glyph.advance();
            if glyph.char_is_word_separator() {
                advance += self.justification_adjustment;
            }
        }
        Some((start.unwrap_or(advance), advance))
    }

    /// Given a point relative to this [`TextFragment`], find the most appropriate
    /// character offset.
    ///
    /// Note that the given point may be outside the [`TextFragment`]'s content rect:
    ///
    ///  - If the point is vertically above the [`TextFragment`] the first offset will be returned.
    ///  - If the point is vertically below the [`TextFragment`], `None` will be returned.
    pub(crate) fn character_offset(
        &self,
        point_in_fragment: Point2D<Au, CSSPixel>,
    ) -> Option<Utf32CodeUnits> {
        self.unmapped_character_offset(point_in_fragment)
            .map(|character_offset| {
                self.run_data
                    .map_transformed_offset_to_dom_offset(character_offset)
            })
    }

    /// Like [`Self::character_offset`], but returning the character offset in layout text (after
    /// applying white space collapse and the `text-transform` property), instead of the original DOM
    /// text.
    fn unmapped_character_offset(
        &self,
        point_in_fragment: Point2D<Au, CSSPixel>,
    ) -> Option<Utf32CodeUnits> {
        // Sanderling: vertical text is searched as if it were horizontal.
        let rect = self.base.rect();
        let writing_mode = self.style().writing_mode;
        let (point_in_fragment, height, end_of_fragment) = if !writing_mode.is_vertical() {
            (point_in_fragment, rect.height(), rect.max_y())
        } else {
            let point = match goes_upwards(writing_mode) {
                true => Point2D::new(rect.height() - point_in_fragment.y, point_in_fragment.x),
                false => Point2D::new(point_in_fragment.y, rect.width() - point_in_fragment.x),
            };
            (point, rect.width(), rect.width())
        };

        // If the click was far enough above the top of the fragment, then pick the first index.
        let max_vertical_offset = height.scale_by(0.25);
        if point_in_fragment.y < -max_vertical_offset {
            return Some(self.character_range_in_dom_node.start);
        }

        // If the click was below the fragment, return `None`, which will cause the
        // caller to move the cursor to the end.
        //
        // TODO: It would be nice to just return the last offset here, but <textarea>
        // does not currently make a fragment for all selection indices.
        if point_in_fragment.y > end_of_fragment + max_vertical_offset {
            return None;
        }

        let mut current_character = self.character_range_in_dom_node.start;
        let mut current_offset = Au::zero();
        for glyph_store in &self.glyphs {
            for glyph in glyph_store.glyphs() {
                let mut advance = glyph.advance();
                if glyph.char_is_word_separator() {
                    advance += self.justification_adjustment;
                }
                if current_offset + advance.scale_by(0.5) >= point_in_fragment.x {
                    return Some(current_character);
                }
                current_offset += advance;
                current_character += glyph.character_count();
            }
        }

        Some(current_character)
    }

    fn scrollable_overflow_for_parent(&self) -> PhysicalRect<Au> {
        let rect = self.base.rect();
        let mut hanging_advance = Au::zero();
        for slice in self.glyphs.iter().rev() {
            hanging_advance += slice.hangable_advance();
            if slice.has_non_hangable_non_removable_content() {
                break;
            }
        }

        let writing_mode = self.writing_mode();
        let size = LogicalVec2::from_physical_size(&rect.size, writing_mode);
        LogicalRect {
            start_corner: LogicalVec2::zero(),
            size: LogicalVec2 {
                inline: size.inline - hanging_advance,
                block: size.block,
            },
        }
        .as_physical(writing_mode, size)
        .translate(rect.origin.to_vector())
    }

    fn writing_mode(&self) -> WritingMode {
        let mut writing_mode = self.style().writing_mode;
        let is_rtl = self
            .glyphs
            .first()
            .is_some_and(|shaped_text| shaped_text.is_rtl());

        // If the directionality of the run is different from the parent writing mode then,
        // invert the RTL-related bits.
        if is_rtl == writing_mode.is_bidi_ltr() {
            writing_mode ^= WritingMode::RTL | WritingMode::INLINE_REVERSED;
        }

        writing_mode
    }
}

impl ImageFragment {
    pub fn print(&self, tree: &mut PrintTree) {
        tree.add_item(format!("Image {:?}", self.base,));
    }
}

impl IFrameFragment {
    pub fn print(&self, tree: &mut PrintTree) {
        tree.add_item(format!(
            "IFrame {:?} pipeline={:?}",
            self.base, self.pipeline_id,
        ));
    }
}

impl CollapsedBlockMargins {
    pub fn from_margin(margin: &LogicalSides<Au>) -> Self {
        Self {
            collapsed_through: false,
            start: CollapsedMargin::new(margin.block_start),
            end: CollapsedMargin::new(margin.block_end),
        }
    }

    pub fn zero() -> Self {
        Self {
            collapsed_through: false,
            start: CollapsedMargin::zero(),
            end: CollapsedMargin::zero(),
        }
    }
}

impl CollapsedMargin {
    pub fn zero() -> Self {
        Self {
            max_positive: Au::zero(),
            min_negative: Au::zero(),
        }
    }

    pub fn new(margin: Au) -> Self {
        Self {
            max_positive: margin.max(Au::zero()),
            min_negative: margin.min(Au::zero()),
        }
    }

    pub fn adjoin(&self, other: &Self) -> Self {
        Self {
            max_positive: self.max_positive.max(other.max_positive),
            min_negative: self.min_negative.min(other.min_negative),
        }
    }

    pub fn adjoin_assign(&mut self, other: &Self) {
        *self = self.adjoin(other);
    }

    pub fn solve(&self) -> Au {
        self.max_positive + self.min_negative
    }
}

/// A token which ensures the calculation of cumulative containing block origins for
/// fragments in the fragment tree. Stacking context tree construction pre-warms them,
/// and layout queries resolve them lazily in O(depth) memoized by `layout_generation`.
pub(crate) enum CumulativeContentRectCalculation<'a> {
    /// This token variant is for the purpose of a layout query. Cumulative parent origins
    /// are resolved lazily on demand in O(depth) using `layout_thread.layout_generation()`.
    Lazy { layout_thread: &'a LayoutThread },
    /// This token variant is used when the code can guarantee that stacking context
    /// tree construction has already taken place.
    ///
    /// Note: Using this before stacking context tree construction can lead
    /// to incorrect layout or layout query results!
    AlreadyDoneWithStackingContextTree,
}

impl<'a> From<&'a LayoutThread> for CumulativeContentRectCalculation<'a> {
    fn from(layout_thread: &'a LayoutThread) -> Self {
        Self::Lazy { layout_thread }
    }
}

/// Sanderling: whether the letters of vertical text follow each other from bottom to top.
pub(crate) fn goes_upwards(writing_mode: WritingMode) -> bool {
    writing_mode.is_vertical_lr() && !writing_mode.is_line_inverted()
}

/// Sanderling: a part of the area of a piece of text, between two distances from where its letters
/// start.
pub(crate) fn part_of_text_area(
    area: PhysicalRect<Au>,
    writing_mode: WritingMode,
    start: Au,
    end: Au,
) -> PhysicalRect<Au> {
    if !writing_mode.is_vertical() {
        PhysicalRect::new(
            PhysicalPoint::new(area.min_x() + start, area.min_y()),
            PhysicalSize::new(end - start, area.height()),
        )
    } else {
        let top = match goes_upwards(writing_mode) {
            true => area.max_y() - end,
            false => area.min_y() + start,
        };
        PhysicalRect::new(
            PhysicalPoint::new(area.min_x(), top),
            PhysicalSize::new(area.width(), end - start),
        )
    }
}

/// A temporary data structure to contain fragments that are meant to be
/// children of another fragment.
#[derive(Clone, MallocSizeOf)]
pub(crate) enum FragmentChildren {
    Logical(Vec<FragmentAndLogicalRect>),
}

impl Default for FragmentChildren {
    fn default() -> Self {
        Self::Logical(Default::default())
    }
}

impl FragmentChildren {
    pub(crate) fn fragments(&self) -> impl Iterator<Item = &Fragment> {
        match self {
            FragmentChildren::Logical(fragment_and_logical_rects) => fragment_and_logical_rects
                .iter()
                .map(|fragment_and_logical_rect| &fragment_and_logical_rect.fragment),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        match self {
            FragmentChildren::Logical(fragment_and_logical_rects) => {
                fragment_and_logical_rects.is_empty()
            },
        }
    }

    pub(crate) fn len(&self) -> usize {
        match self {
            FragmentChildren::Logical(fragment_and_logical_rects) => {
                fragment_and_logical_rects.len()
            },
        }
    }

    pub(crate) fn into_physical_fragments(
        self,
        writing_mode: WritingMode,
        container_size: LogicalVec2<Au>,
    ) -> Vec<Fragment> {
        match self {
            FragmentChildren::Logical(fragment_and_logical_rects) => fragment_and_logical_rects
                .into_iter()
                .map(|fragment_and_logical_rect| {
                    fragment_and_logical_rect.fragment.set_rect(
                        fragment_and_logical_rect
                            .logical_rect
                            .as_physical(writing_mode, container_size),
                    );
                    fragment_and_logical_rect.fragment
                })
                .collect(),
        }
    }

    pub(crate) fn append(&mut self, mut other: Self) {
        match (self, &mut other) {
            (Self::Logical(fragments), Self::Logical(other_fragments)) => {
                fragments.append(other_fragments)
            },
        }
    }
}
