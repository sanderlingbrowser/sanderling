/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: contents in columns, <https://drafts.csswg.org/css-multicol/>.
//!
//! The contents are laid out as one long column. Then this looks for places where they may be cut,
//! finds the smallest height that needs no more than the wanted number of columns, and moves the
//! fragments to their columns. Blocks that go on in the next column are cut in two.
//!
//! Tables, flexible boxes, grids and boxes that scroll stay in one piece. Pages that are written
//! from top to bottom have no columns.

use app_units::Au;
use script::layout_dom::ServoDangerousStyleElement;
use style::Zero;
use style::computed_values::border_style::T as BorderStyle;
use style::properties::ComputedValues;
use style::selector_parser::PseudoElement;
use style::values::computed::column::ColumnCount;
use style::values::computed::length::NonNegativeLengthOrAuto;
use style::values::computed::{Color, ColumnFill, ColumnSpan, ColumnWrap};
use style::values::generics::length::GenericLengthPercentageOrNormal;
use style::values::specified::box_::{BreakBetween, BreakWithin};

use super::{BlockContainer, BlockLevelBox};
use crate::cell::ArcRefCell;
use crate::containing_block::ContainingBlock;
use crate::context::LayoutContext;
use crate::fragment_tree::{
    BaseFragmentInfo, BoxFragment, Fragment, FragmentAndLogicalRect, FragmentChildren,
    PhysicalBoxSides, PositioningFragment, WithLogicalRect,
};
use crate::geom::{LogicalRect, LogicalVec2, PhysicalRect, PhysicalSides};
use crate::sizing::{ContentSizes, SizeConstraint};

/// More columns than this are not made where they wrap. The last one takes the rest.
const MOST_COLUMNS: usize = 10_000;

/// The number of columns, their width and the gap between them.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Columns {
    count: usize,
    width: Au,
    gap: Au,
    /// Between two rows of columns.
    row_gap: Au,
    /// `column-height`
    height: Option<Au>,
    wraps: bool,
    is_balanced: bool,
    together: LinesTogether,
}

/// How many lines of a paragraph stay together at its start and at its end, if it can be helped.
#[derive(Clone, Copy, Debug)]
struct LinesTogether {
    orphans: usize,
    widows: usize,
}

impl LinesTogether {
    fn new(style: &ComputedValues) -> Self {
        let text = style.get_inherited_text();
        Self {
            orphans: text.orphans.0.max(1) as usize,
            widows: text.widows.0.max(1) as usize,
        }
    }
}

fn gap_of(style: &ComputedValues, inline_size: Au) -> Au {
    match &style.get_position().column_gap {
        GenericLengthPercentageOrNormal::LengthPercentage(gap) => gap.0.to_used_value(inline_size),
        GenericLengthPercentageOrNormal::Normal => {
            style.get_font().font_size.computed_size().into()
        },
    }
}

fn wanted_count(style: &ComputedValues) -> Option<usize> {
    match style.get_column().column_count {
        ColumnCount::Integer(count) => Some((count.0 as usize).max(1)),
        ColumnCount::Auto => None,
    }
}

fn wanted_width(style: &ComputedValues) -> Option<Au> {
    match style.get_column().column_width {
        NonNegativeLengthOrAuto::LengthPercentage(width) => Some(Au::from(width.0)),
        NonNegativeLengthOrAuto::Auto => None,
    }
}

impl Columns {
    /// <https://drafts.csswg.org/css-multicol/#pseudo-algorithm>
    pub(super) fn new(style: &ComputedValues, inline_size: Au) -> Option<Self> {
        if !style.get_column().is_multicol() || style.writing_mode.is_vertical() {
            return None;
        }
        let gap = gap_of(style, inline_size);
        let count = match (wanted_count(style), wanted_width(style)) {
            (None, None) => return None,
            (Some(count), None) => count,
            (count, Some(width)) => {
                // A width of zero counts as one pixel.
                let width = width.max(Au::from_px(1));
                let fitting =
                    ((inline_size + gap).0.max(0) / (width + gap).0.max(1)).max(1) as usize;
                count.map_or(fitting, |count| count.min(fitting))
            },
        };
        // More columns than this have no room for anything.
        let count = count.min(1000);
        let gaps = gap * (count as i32 - 1);
        let row_gap = match &style.get_position().row_gap {
            GenericLengthPercentageOrNormal::LengthPercentage(gap) => {
                gap.0.to_used_value(Au::zero())
            },
            GenericLengthPercentageOrNormal::Normal => {
                style.get_font().font_size.computed_size().into()
            },
        };
        let column = style.get_column();
        let height = match column.column_height {
            // Nothing would ever fit into less than a pixel.
            NonNegativeLengthOrAuto::LengthPercentage(height) => {
                Some(Au::from(height.0).max(Au::from_px(1)))
            },
            NonNegativeLengthOrAuto::Auto => None,
        };
        Some(Self {
            count,
            width: ((inline_size - gaps) / count as i32).max(Au::zero()),
            gap,
            row_gap,
            height,
            wraps: match column.column_wrap {
                ColumnWrap::Auto => height.is_some(),
                ColumnWrap::Nowrap => false,
                ColumnWrap::Wrap => true,
            },
            is_balanced: column.column_fill == ColumnFill::Balance,
            together: LinesTogether::new(style),
        })
    }

    pub(super) fn width(&self) -> Au {
        self.width
    }

    fn start(&self, column: usize) -> Au {
        let place = match self.wraps {
            true => column % self.count,
            false => column,
        };
        (self.width + self.gap) * place as i32
    }
}

/// How wide a box with columns would like to be, from what its contents would like.
pub(crate) fn content_sizes(style: &ComputedValues, contents: ContentSizes) -> ContentSizes {
    if !style.get_column().is_multicol() || style.writing_mode.is_vertical() {
        return contents;
    }
    let gap = gap_of(style, Au::zero());
    let count = wanted_count(style).unwrap_or(1) as i32;
    let across = |width: Au| {
        Au::from_f64_px((width.to_f64_px() * count as f64) + gap.to_f64_px() * (count - 1) as f64)
    };
    match wanted_width(style) {
        // With both, `column-count` is only the most there may be.
        Some(width) => ContentSizes {
            min_content: contents.min_content.min(width),
            max_content: across(contents.max_content.max(width)),
        },
        None => ContentSizes {
            min_content: across(contents.min_content),
            max_content: across(contents.max_content),
        },
    }
}

/// Whether the children of this box have to be laid out in parts, because some of them go across
/// all columns.
pub(super) fn has_spanning_children(contents: &BlockContainer) -> bool {
    match contents {
        BlockContainer::BlockLevelBoxes(boxes) => {
            boxes.iter().any(|child| spans_columns(&child.borrow()))
        },
        BlockContainer::InlineFormattingContext(..) => false,
    }
}

pub(super) fn spans_columns(child: &BlockLevelBox) -> bool {
    match child {
        BlockLevelBox::Independent(context) => {
            context.base.style.get_column().column_span == ColumnSpan::All
        },
        _ => false,
    }
}

/// A place between two lines or blocks.
#[derive(Clone, Copy, Debug)]
struct Cut {
    /// Where what comes before ends.
    end: Au,
    /// Where what comes after starts.
    start: Au,
    is_forced: bool,
    /// Better not here.
    is_bad: bool,
}

#[derive(Clone, Copy, Debug)]
struct Column {
    start: Au,
    /// Where the contents of this column end, as seen from its start.
    height: Au,
    /// Where its row starts, and how high the columns in it are.
    row_start: Au,
    row_height: Au,
}

impl Column {
    fn new(start: Au, end: Au) -> Self {
        Self {
            start,
            height: (end - start).max(Au::zero()),
            row_start: Au::zero(),
            row_height: Au::zero(),
        }
    }
}

/// A place in the contents, and the first cut after it.
#[derive(Clone, Copy, Default)]
struct Place {
    start: Au,
    next: usize,
}

#[derive(Default)]
struct Cuts {
    cuts: Vec<Cut>,
    /// From where to where each float goes.
    floats: Vec<(Au, Au)>,
}

/// What comes before a place in its parent.
#[derive(Clone, Copy)]
struct Before {
    end: Au,
    break_after: BreakBetween,
}

fn is_forced(value: BreakBetween) -> bool {
    matches!(value, BreakBetween::Always | BreakBetween::Column)
}

fn is_avoided(value: BreakBetween) -> bool {
    matches!(value, BreakBetween::Avoid | BreakBetween::AvoidColumn)
}

/// The value of `break-before`, or that of a first child if that asks for a break.
fn break_before(block: &BlockLevelBox) -> BreakBetween {
    let own = block.with_base(|base| base.style.get_box().break_before);
    if is_forced(own) {
        return own;
    }
    match inner_blocks(block, |blocks| {
        blocks
            .iter()
            .find(|child| is_in_flow(&child.borrow()))
            .map(|child| break_before(&child.borrow()))
    }) {
        Some(inner) if is_forced(inner) || own == BreakBetween::Auto => inner,
        _ => own,
    }
}

fn break_after(block: &BlockLevelBox) -> BreakBetween {
    let own = block.with_base(|base| base.style.get_box().break_after);
    if is_forced(own) {
        return own;
    }
    match inner_blocks(block, |blocks| {
        blocks
            .iter()
            .rfind(|child| is_in_flow(&child.borrow()))
            .map(|child| break_after(&child.borrow()))
    }) {
        Some(inner) if is_forced(inner) || own == BreakBetween::Auto => inner,
        _ => own,
    }
}

fn inner_blocks<T>(
    block: &BlockLevelBox,
    callback: impl FnOnce(&[ArcRefCell<BlockLevelBox>]) -> Option<T>,
) -> Option<T> {
    match block {
        BlockLevelBox::SameFormattingContextBlock(block) => match &block.contents {
            BlockContainer::BlockLevelBoxes(blocks) => callback(blocks),
            BlockContainer::InlineFormattingContext(..) => None,
        },
        _ => None,
    }
}

fn is_in_flow(block: &BlockLevelBox) -> bool {
    matches!(
        block,
        BlockLevelBox::SameFormattingContextBlock(..) | BlockLevelBox::Independent(..)
    )
}

/// The contents of a block that may be cut.
fn contents_to_cut(block: &BlockLevelBox) -> Option<(&BlockContainer, LinesTogether)> {
    match block {
        BlockLevelBox::SameFormattingContextBlock(block)
            if block.base.style.get_box().break_inside == BreakWithin::Auto ||
                block.base.style.get_box().break_inside == BreakWithin::AvoidPage =>
        {
            Some((&block.contents, LinesTogether::new(&block.base.style)))
        },
        _ => None,
    }
}

fn border_area(fragment: &BoxFragment, content_start: Au) -> (Au, Au) {
    let height = fragment.content_rect().size.height;
    (
        content_start - fragment.padding().top - fragment.border().top,
        content_start + height + fragment.padding().bottom + fragment.border().bottom,
    )
}

fn start_of(fragment: &Fragment) -> Au {
    fragment
        .base()
        .map_or(Au::zero(), |base| base.rect().origin.y)
}

impl Cuts {
    /// `children` are the fragments of the contents and where they start.
    fn collect(
        &mut self,
        contents: &BlockContainer,
        together: LinesTogether,
        children: &[(&Fragment, Au)],
    ) {
        match contents {
            BlockContainer::BlockLevelBoxes(blocks) => self.collect_blocks(blocks, children),
            BlockContainer::InlineFormattingContext(..) => self.collect_lines(together, children),
        }
    }

    fn collect_blocks(
        &mut self,
        blocks: &[ArcRefCell<BlockLevelBox>],
        children: &[(&Fragment, Au)],
    ) {
        let mut before: Option<Before> = None;
        for (block, (fragment, content_start)) in blocks.iter().zip(children) {
            let block = &*block.borrow();
            match fragment {
                Fragment::Float(float) => {
                    self.floats.push(border_area(float, *content_start));
                },
                Fragment::Box(_) | Fragment::LayoutRoot(_) if is_in_flow(block) => {
                    let Some(fragment) = fragment.retrieve_box_fragment() else {
                        continue;
                    };
                    let (start, end) = border_area(&fragment, *content_start);
                    if let Some(before) = before {
                        let break_before = break_before(block);
                        let is_forced = is_forced(before.break_after) || is_forced(break_before);
                        self.cuts.push(Cut {
                            end: before.end,
                            // The space above a block stays after a break that was asked for.
                            start: if is_forced {
                                start - fragment.margin().top.max(Au::zero())
                            } else {
                                start
                            },
                            is_forced,
                            is_bad: is_avoided(before.break_after) || is_avoided(break_before),
                        });
                    }
                    before = Some(Before {
                        end,
                        break_after: break_after(block),
                    });
                    if let Some((contents, together)) = contents_to_cut(block) {
                        self.collect(contents, together, &starts(&fragment, *content_start));
                    }
                },
                _ => {},
            }
        }
    }

    fn collect_lines(&mut self, together: LinesTogether, children: &[(&Fragment, Au)]) {
        let lines: Vec<_> = children
            .iter()
            .filter_map(|(fragment, start)| match fragment {
                Fragment::Positioning(line) if line.is_line_box() => {
                    for child in &line.children {
                        if let Fragment::Float(float) = child {
                            self.floats
                                .push(border_area(float, *start + start_of(child)));
                        }
                    }
                    let height = line.base.rect().size.height;
                    (!height.is_zero()).then_some((*start, *start + height))
                },
                _ => None,
            })
            .collect();
        for (number, pair) in lines.windows(2).enumerate() {
            let before = number + 1;
            self.cuts.push(Cut {
                end: pair[0].1,
                start: pair[1].0,
                is_forced: false,
                is_bad: before < together.orphans || lines.len() - before < together.widows,
            });
        }
    }

    /// No cuts through floats, if there are others.
    fn mind_floats(&mut self) {
        if self.floats.is_empty() {
            return;
        }
        for cut in &mut self.cuts {
            for (start, end) in &self.floats {
                if *start < cut.start && *end > cut.start {
                    cut.is_bad = true;
                    cut.end = cut.end.max(*end);
                }
            }
        }
    }

    /// The columns that contents of this length need, and whether all of the cuts are good ones.
    /// Starts at `place`, and leaves there where the contents go on after the last column if they
    /// need more than `most` columns.
    fn columns(
        &self,
        place: &mut Place,
        most: usize,
        height: Au,
        length: Au,
    ) -> (Vec<Column>, bool) {
        let mut columns = Vec::new();
        let mut are_good = true;
        let Place {
            mut start,
            mut next,
        } = *place;
        loop {
            let limit = start + height;
            let mut best: Option<usize> = None;
            let mut fallback: Option<usize> = None;
            let mut is_full = false;
            for (index, cut) in self.cuts.iter().enumerate().skip(next) {
                if cut.start <= start && !cut.is_forced {
                    continue;
                }
                if cut.end > limit {
                    // Nothing fits: too much in the column is better than nothing.
                    if best.is_none() && fallback.is_none() {
                        fallback = Some(index);
                    }
                    is_full = true;
                    break;
                }
                if cut.is_forced {
                    best = Some(index);
                    is_full = true;
                    break;
                }
                if cut.is_bad {
                    fallback = Some(index);
                } else {
                    best = Some(index);
                }
            }
            if !is_full && length <= limit {
                break;
            }
            are_good &= best.is_some();
            let Some(index) = best.or(fallback) else {
                break;
            };
            let cut = self.cuts[index];
            columns.push(Column::new(start, cut.end));
            start = cut.start.max(start);
            next = index + 1;
            if columns.len() == most {
                *place = Place { start, next };
                return (columns, are_good);
            }
        }
        columns.push(Column::new(start, length));
        *place = Place {
            start: length.max(start),
            next: self.cuts.len(),
        };
        (columns, are_good)
    }

    /// Columns that are as short as they can be, without needing more than `count`.
    fn balanced(&self, place: Place, count: usize, length: Au) -> Vec<Column> {
        let cuts = self.cuts[place.next..].iter();
        let forced = cuts
            .filter(|cut| cut.is_forced && cut.end <= length)
            .count();
        let count = count.max(forced + 1);
        let fits = |height: Au| {
            let (columns, are_good) =
                self.columns(&mut place.clone(), usize::MAX, height, length);
            are_good && columns.len() <= count
        };
        let rest = (length - place.start).max(Au::zero());
        let mut too_low = rest / count as i32 - Au(1);
        let mut enough = rest.max(Au(1));
        while enough.0 - too_low.0 > 1 {
            let middle = Au(too_low.0 + (enough.0 - too_low.0) / 2);
            if fits(middle) {
                enough = middle;
            } else {
                too_low = middle;
            }
        }
        self.columns(&mut place.clone(), usize::MAX, enough, length)
            .0
    }

    /// Rows of columns, <https://drafts.csswg.org/css-multicol-2/#cwr>. Without a height, only
    /// breaks that are asked for start a new row.
    fn rows(&self, layout: &Columns, height: Option<Au>, length: Au) -> Vec<Column> {
        let mut columns: Vec<Column> = Vec::new();
        let mut place = Place::default();
        let mut row_start = Au::zero();
        loop {
            let before = place;
            let count = match columns.len() >= MOST_COLUMNS {
                true => usize::MAX,
                false => layout.count,
            };
            let (mut row, _) =
                self.columns(&mut place, count, height.unwrap_or(Au::new(i32::MAX / 4)), length);
            let is_last = place.next >= self.cuts.len() && place.start >= length;
            let mut row_height = height;
            if height.is_none() || (is_last && layout.is_balanced) {
                let end = row.last().map_or(length, |column| column.start + column.height);
                row = self.balanced(before, layout.count, end);
                row_height = None;
            }
            // Nothing may stand below the contents of this row.
            row.truncate(count);
            let row_height = row_height.unwrap_or_else(|| highest(&row));
            for column in &mut row {
                column.row_start = row_start;
                column.row_height = row_height;
            }
            // Each row starts with a column at the start, also after one with too few.
            columns.extend(row);
            if is_last {
                return columns;
            }
            row_start += row_height + layout.row_gap;
        }
    }
}

fn starts(fragment: &BoxFragment, content_start: Au) -> Vec<(&Fragment, Au)> {
    fragment
        .children
        .iter()
        .map(|child| (child, content_start + start_of(child)))
        .collect()
}

fn highest(columns: &[Column]) -> Au {
    columns
        .iter()
        .map(|column| column.height)
        .max()
        .unwrap_or_default()
}

fn column_at(columns: &[Column], place: Au) -> usize {
    columns
        .partition_point(|column| column.start <= place)
        .saturating_sub(1)
}

/// Contents that have been put into columns.
pub(crate) struct Placed {
    pub fragments: Vec<FragmentAndLogicalRect>,
    pub block_size: Au,
    columns: Vec<Column>,
    layout: Columns,
}

impl Placed {
    /// Where something is now that has no fragment yet, such as an absolutely positioned box.
    pub(super) fn moved(&self, place: LogicalVec2<Au>) -> LogicalVec2<Au> {
        let column = column_at(&self.columns, place.block);
        LogicalVec2 {
            inline: place.inline + self.layout.start(column),
            block: place.block - self.columns[column].start + self.columns[column].row_start,
        }
    }
}

impl Columns {
    /// Puts contents into columns. `length` is how long they are in one column, and
    /// `available_height` says how high the columns may be at most, if they would like to be as
    /// high as it is told.
    pub(super) fn place(
        self,
        contents: &BlockContents<'_>,
        fragments: Vec<FragmentAndLogicalRect>,
        length: Au,
        constraint: SizeConstraint,
        available_height: impl FnOnce(Au) -> Au,
    ) -> Placed {
        let mut cuts = Cuts::default();
        let children: Vec<_> = fragments
            .iter()
            .map(|child| (&child.fragment, child.logical_rect.start_corner.block))
            .collect();
        match contents {
            BlockContents::All(contents) => cuts.collect(contents, self.together, &children),
            BlockContents::Part(blocks) => cuts.collect_blocks(blocks, &children),
        }
        cuts.mind_floats();
        let whole = Place::default();
        let (definite, most) = match constraint {
            SizeConstraint::Definite(size) => (Some(size), Some(size)),
            SizeConstraint::MinMax(_, most) => (None, most),
        };
        let (columns, block_size) = if self.wraps {
            let height = self.height.or(definite).map(|it| it.max(Au::from_px(1)));
            let columns = cuts.rows(&self, height, length);
            let block_size = columns
                .last()
                .map_or(Au::zero(), |column| column.row_start + column.row_height);
            (columns, block_size)
        } else {
            let limited = |height: Au| {
                let height = height.max(Au(1));
                cuts.columns(&mut whole.clone(), usize::MAX, height, length)
                    .0
            };
            let (mut columns, mut height) = match (self.is_balanced, self.height.or(most)) {
                // One after the other, each as full as it can be.
                (false, Some(height)) => {
                    let columns = limited(height);
                    let highest = highest(&columns);
                    (columns, if self.height.or(definite).is_some() { height } else { highest })
                },
                _ => {
                    let columns = cuts.balanced(whole, self.count, length);
                    let height = highest(&columns);
                    (columns, height)
                },
            };
            if let Some(most) = self.height &&
                most < height
            {
                columns = limited(most);
                height = most;
            }
            let block_size = height;
            let available = available_height(block_size);
            if available < block_size {
                columns = limited(available);
                height = available;
            }
            for column in &mut columns {
                column.row_height = height;
            }
            (columns, block_size)
        };

        let mover = Mover { columns: &columns };
        let blocks = match contents {
            BlockContents::All(BlockContainer::BlockLevelBoxes(blocks)) => &blocks[..],
            BlockContents::All(BlockContainer::InlineFormattingContext(..)) => &[],
            BlockContents::Part(blocks) => blocks,
        };
        let mut placed = Vec::with_capacity(fragments.len());
        for (index, child) in fragments.into_iter().enumerate() {
            let LogicalRect {
                start_corner: corner,
                size,
            } = child.logical_rect;
            for piece in mover.pieces(child.fragment, corner.block, blocks.get(index), 0) {
                placed.push(WithLogicalRect::new(
                    piece.fragment,
                    LogicalRect {
                        start_corner: LogicalVec2 {
                            inline: corner.inline + self.start(piece.column),
                            block: piece.content_start + columns[piece.column].row_start,
                        },
                        size: LogicalVec2 {
                            inline: size.inline,
                            block: piece.content_height.unwrap_or(size.block),
                        },
                    },
                ));
            }
        }
        Placed {
            fragments: placed,
            block_size,
            columns,
            layout: self,
        }
    }

    /// The place of the last column, if there are more than there is room for. Without it nobody
    /// could scroll to the end of a column that isn't full.
    pub(super) fn overflowing(
        &self,
        style: &servo_arc::Arc<ComputedValues>,
        placed: &Placed,
        containing_block: &ContainingBlock,
    ) -> Option<FragmentAndLogicalRect> {
        let last = placed.columns.len().checked_sub(1)?;
        if last < self.count || self.wraps {
            return None;
        }
        let rect = LogicalRect {
            start_corner: LogicalVec2 {
                inline: self.start(last),
                block: Au::zero(),
            },
            size: LogicalVec2 {
                inline: self.width,
                block: highest(&placed.columns),
            },
        };
        let place = PositioningFragment::new_anonymous(
            style.clone(),
            rect.as_physical_deprecated(containing_block),
            FragmentChildren::default(),
            true, /* is_line_box */
        );
        Some(WithLogicalRect::new(Fragment::Positioning(place), rect))
    }

    /// The lines between columns that have something in them.
    pub(super) fn rules(
        &self,
        layout_context: &LayoutContext,
        style: &servo_arc::Arc<ComputedValues>,
        placed: &Placed,
    ) -> Vec<FragmentAndLogicalRect> {
        let column = style.get_column();
        let width = column.column_rule_width.0;
        let (rule_style, color) = (column.column_rule_style, column.column_rule_color.clone());
        if width.is_zero() || rule_style == BorderStyle::None || rule_style == BorderStyle::Hidden {
            return Vec::new();
        }
        let color = style.resolve_color(&color);
        let context = &layout_context.style_context;
        let mut rule = (*context
            .stylist
            .style_for_anonymous::<ServoDangerousStyleElement>(
                &context.guards,
                &PseudoElement::ServoAnonymousBox,
                style,
            ))
        .clone();
        let border = rule.mutate_border();
        border.border_left_width = column.column_rule_width.clone();
        border.border_left_style = match rule_style {
            // As between the cells of a table whose borders are one.
            BorderStyle::Inset => BorderStyle::Ridge,
            BorderStyle::Outset => BorderStyle::Groove,
            other => other,
        };
        border.border_left_color = Color::Absolute(color);
        let rule = servo_arc::Arc::new(rule);
        (1..placed.columns.len())
            .filter(|column| !self.wraps || !column.is_multiple_of(self.count))
            .map(|column| {
                let Column {
                    height,
                    row_start,
                    row_height,
                    ..
                } = placed.columns[column - 1];
                let height = row_height.max(height).max(placed.columns[column].height);
                let rect = LogicalRect {
                    start_corner: LogicalVec2 {
                        inline: self.start(column) - (self.gap + width) / 2,
                        block: row_start,
                    },
                    size: LogicalVec2 {
                        inline: Au::zero(),
                        block: height,
                    },
                };
                let is_rtl = !style.writing_mode.is_bidi_ltr();
                let mut sides = PhysicalBoxSides::zero();
                sides.border = PhysicalSides::new(Au::zero(), Au::zero(), Au::zero(), width);
                let mut rect_with_border = rect;
                if !is_rtl {
                    rect_with_border.start_corner.inline += width;
                }
                let fragment = BoxFragment::new(
                    BaseFragmentInfo::anonymous(),
                    rule.clone(),
                    FragmentChildren::default(),
                    PhysicalRect::zero(),
                    sides,
                    None,
                );
                WithLogicalRect::new(Fragment::Box(fragment.into_arc()), rect_with_border)
            })
            .collect()
    }
}

/// What is put into columns together.
#[derive(Clone, Copy)]
pub(crate) enum BlockContents<'a> {
    All(&'a BlockContainer),
    /// Some of the children of a box, up to the next one that goes across all columns.
    Part(&'a [ArcRefCell<BlockLevelBox>]),
}

struct Piece {
    column: usize,
    fragment: Fragment,
    /// Where its contents start in the column.
    content_start: Au,
    /// `None` if it is whole.
    content_height: Option<Au>,
}

struct Mover<'a> {
    columns: &'a [Column],
}

impl Mover<'_> {
    /// The parts of a fragment. The first is in the column `earliest` or a later one.
    fn pieces(
        &self,
        fragment: Fragment,
        content_start: Au,
        block: Option<&ArcRefCell<BlockLevelBox>>,
        earliest: usize,
    ) -> Vec<Piece> {
        let whole = |fragment: Fragment, start: Au| {
            let column = column_at(self.columns, start).max(earliest);
            vec![Piece {
                column,
                fragment,
                content_start: content_start - self.columns[column].start,
                content_height: None,
            }]
        };
        let original = match &fragment {
            Fragment::Box(original) => original.clone(),
            Fragment::Float(float) => {
                let start = border_area(float, content_start).0;
                return whole(fragment, start);
            },
            Fragment::LayoutRoot(_) if block.is_some_and(|block| is_in_flow(&block.borrow())) => {
                let start = fragment
                    .retrieve_box_fragment()
                    .map_or(content_start, |root| border_area(&root, content_start).0);
                return whole(fragment, start);
            },
            _ => return whole(fragment, content_start),
        };
        let (start, end) = border_area(&original, content_start);
        let first = column_at(self.columns, start).max(earliest);
        let last = self
            .columns
            .partition_point(|column| column.start < end)
            .saturating_sub(1)
            .max(first);
        let Some(block) = block else {
            return whole(fragment, start);
        };
        let block = &*block.borrow();
        let Some((contents, _)) = contents_to_cut(block).filter(|_| last > first) else {
            return whole(fragment, start);
        };

        let blocks = match contents {
            BlockContainer::BlockLevelBoxes(blocks) => &blocks[..],
            BlockContainer::InlineFormattingContext(..) => &[],
        };
        let content_end = content_start + original.content_rect().size.height;
        // Where the contents of each piece start and end in their column.
        let areas: Vec<_> = (first..=last)
            .map(|column| {
                let start_of_column = self.columns[column].start;
                let start = if column == first {
                    content_start - start_of_column
                } else {
                    (content_start - start_of_column).max(Au::zero())
                };
                let end = if column == last {
                    content_end - start_of_column
                } else {
                    self.columns[column]
                        .row_height
                        .max(self.columns[column].height)
                };
                (start, end.max(start))
            })
            .collect();
        let mut children: Vec<Vec<Fragment>> = areas.iter().map(|_| Vec::new()).collect();
        for (index, child) in original.children.iter().enumerate() {
            let child_start = content_start + start_of(child);
            for piece in self.pieces(child.clone(), child_start, blocks.get(index), first) {
                let number = piece.column.min(last) - first;
                if let Some(base) = piece.fragment.base() {
                    let mut rect = base.rect();
                    rect.origin.y = piece.content_start - areas[number].0;
                    base.set_rect(rect);
                }
                children[number].push(piece.fragment);
            }
        }

        let mut pieces = Vec::with_capacity(areas.len());
        for (number, ((start, end), children)) in areas.into_iter().zip(children).enumerate() {
            let column = first + number;
            let mut rect = original.content_rect();
            rect.origin.y = start;
            rect.size.height = end - start;
            let piece = original
                .piece(children, rect, column == first, column == last)
                .into_arc();
            pieces.push(Piece {
                column,
                fragment: Fragment::Box(piece),
                content_start: start,
                content_height: Some(end - start),
            });
        }
        block.with_base(|base| {
            // The fragment that is kept for next time has lost its children to these pieces.
            base.forget_layout_but_not_sizes();
            base.clear_fragments();
            for piece in &pieces {
                base.add_fragment(piece.fragment.clone());
            }
        });
        pieces
    }
}
