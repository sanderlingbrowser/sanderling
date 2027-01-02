/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: grids that use the columns or rows of the grid around them.
//! <https://drafts.csswg.org/css-grid-2/#subgrids>
//!
//! The outer grid places a subgrid like any other item. To size a subgridded axis, it asks for
//! the items inside of the subgrid ([`TaffyContainerContext::collect_subgrid_items`]). Where they
//! are in the subgrid comes from a layout of the subgrid that does not lay out its contents
//! ([`Purpose`]). The subgrid is then given the finished tracks, and lays out with them as if they
//! had been written in its style.

use std::sync::Arc;

use app_units::Au;
use style::properties::ComputedValues;
use style::values::CustomIdent;
use style::values::computed::{Contain, GridTemplateAreas};
use style::values::generics::grid::{
    GridTemplateComponent, LineNameList, LineNameListValue, RepeatCount,
};
use style::values::generics::length::GenericLengthPercentageOrNormal;
use style::values::specified::box_::DisplayInside;
use style::{Atom, OwnedSlice, Zero};
use taffy::{AbstractAxis, GridContainerStyle, Line};

use super::layout::{Purpose, TaffyContainerContext};
use super::{TaffyContainer, TaffyItemBox, TaffyItemBoxInner, TaffyStyloStyle};
use crate::cell::ArcRefCell;
use crate::containing_block::{ContainingBlock, ContainingBlockSize};
use crate::context::LayoutContext;
use crate::sizing::SizeConstraint;

type LineNames = OwnedSlice<OwnedSlice<CustomIdent>>;

/// What a subgrid gets from the grid around it, for each axis in which it is a subgrid.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct InheritedTracks {
    pub columns: Option<InheritedAxis>,
    pub rows: Option<InheritedAxis>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct InheritedAxis {
    /// The names of each line, those of the outer grid and those of the subgrid itself.
    pub names: LineNames,
    /// The sizes of the tracks, once they are known.
    pub sizes: Option<TrackSizes>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TrackSizes {
    tracks: Vec<Au>,
    pub gap: Au,
}

impl InheritedAxis {
    pub(crate) fn track_count(&self) -> usize {
        self.names.len() - 1
    }

    pub(crate) fn track(&self, index: usize) -> taffy::TrackSizingFunction {
        match &self.sizes {
            Some(sizes) => taffy::style_helpers::length(sizes.tracks[index].to_f32_px()),
            None => taffy::style_helpers::auto(),
        }
    }
}

impl InheritedTracks {
    pub(crate) fn axes(&self) -> taffy::Size<bool> {
        taffy::Size {
            width: self.columns.is_some(),
            height: self.rows.is_some(),
        }
    }

    fn axis_mut(&mut self, axis: AbstractAxis) -> &mut Option<InheritedAxis> {
        match axis {
            AbstractAxis::Inline => &mut self.columns,
            AbstractAxis::Block => &mut self.rows,
        }
    }
}

fn own_line_names(style: &ComputedValues, axis: AbstractAxis) -> Option<&LineNameList<i32>> {
    let position = style.get_position();
    let template = match axis {
        AbstractAxis::Inline => &position.grid_template_columns,
        AbstractAxis::Block => &position.grid_template_rows,
    };
    match template {
        GridTemplateComponent::Subgrid(names) => Some(names),
        _ => None,
    }
}

/// The axes in which this style makes a grid in a grid a subgrid.
pub(crate) fn subgridded_axes(style: &ComputedValues) -> taffy::Size<bool> {
    let none = taffy::Size {
        width: false,
        height: false,
    };
    let columns = own_line_names(style, AbstractAxis::Inline).is_some();
    let rows = own_line_names(style, AbstractAxis::Block).is_some();
    if !columns && !rows {
        return none;
    }
    // A grid that has to be independent of what is around it is not a subgrid.
    if style.get_box().display.inside() != DisplayInside::Grid ||
        style.get_box().position.is_absolutely_positioned() ||
        style
            .used_containment()
            .intersects(Contain::LAYOUT | Contain::SIZE)
    {
        return none;
    }
    taffy::Size {
        width: columns,
        height: rows,
    }
}

/// The names that the subgrid itself gives to each of its lines.
fn expand_own_line_names(
    names: &LineNameList<i32>,
    line_count: usize,
) -> Vec<OwnedSlice<CustomIdent>> {
    let mut lines = Vec::with_capacity(line_count);
    for value in names.line_names.iter() {
        match value {
            LineNameListValue::LineNames(names) => lines.push(names.clone()),
            LineNameListValue::Repeat(repeat) => {
                let count = match repeat.count {
                    RepeatCount::Number(count) => count.max(0) as usize,
                    _ => {
                        line_count.saturating_sub(names.expanded_line_names_length) /
                            repeat.line_names.len().max(1)
                    },
                };
                for _ in 0..count {
                    if lines.len() >= line_count {
                        break;
                    }
                    lines.extend(repeat.line_names.iter().cloned());
                }
            },
        }
    }
    lines.resize(line_count, Default::default());
    lines
}

/// The value of `grid-template-columns` or `grid-template-rows` that scripts get for a subgrid.
/// <https://drafts.csswg.org/css-grid-2/#resolved-track-list-subgrid>
pub(crate) fn resolved_template(
    style: &ComputedValues,
    axis: AbstractAxis,
    track_count: usize,
) -> Option<String> {
    use style_traits::ToCss;
    let mut result = "subgrid".to_owned();
    for names in expand_own_line_names(own_line_names(style, axis)?, track_count + 1) {
        let names: Vec<_> = names.iter().map(|name| name.to_css_string()).collect();
        result += &format!(" [{}]", names.join(" "));
    }
    Some(result)
}

/// An item inside of a subgrid, seen from the subgrid.
struct CollectedItem {
    item: Option<ArcRefCell<TaffyItemBox>>,
    lines: Line<u16>,
    extra_margin: f32,
    other_size: Option<f32>,
    align_items: taffy::AlignItems,
    justify_items: taffy::AlignItems,
}

/// What the edges of the subgrids around a subgrid add to the items at its edges, and what their
/// gaps add to the others.
#[derive(Clone, Copy)]
struct OuterMargins {
    edges: Line<f32>,
    interior: f32,
}

/// The margins, borders and padding of a subgrid at its start and end in this axis.
fn edges_of(
    container: &TaffyContainer,
    outer_style: &ComputedValues,
    axis: AbstractAxis,
    area_width: Option<f32>,
) -> Line<f32> {
    let containing_block = ContainingBlock {
        size: ContainingBlockSize::new(
            Au::from_f32_px(area_width.unwrap_or(0.0)),
            SizeConstraint::default(),
        ),
        style: outer_style,
    };
    let pbm = container
        .layout_style()
        .padding_border_margin(&containing_block);
    let sides = pbm.padding + pbm.border + pbm.margin.auto_is(Au::zero);
    match axis {
        AbstractAxis::Inline => Line {
            start: sides.inline_start,
            end: sides.inline_end,
        },
        AbstractAxis::Block => Line {
            start: sides.block_start,
            end: sides.block_end,
        },
    }
    .map(Au::to_f32_px)
}

/// The gap of a subgrid. If it says nothing, it has that of the grid around it.
fn gap_of(style: &ComputedValues, axis: AbstractAxis, outer_gap: f32, content_size: f32) -> f32 {
    let position = style.get_position();
    let gap = match axis {
        AbstractAxis::Inline => &position.column_gap,
        AbstractAxis::Block => &position.row_gap,
    };
    match gap {
        GenericLengthPercentageOrNormal::Normal => outer_gap,
        GenericLengthPercentageOrNormal::LengthPercentage(gap) => {
            gap.0.to_used_value(Au::from_f32_px(content_size)).to_f32_px()
        },
    }
}

/// Whether columns are counted from the other side in a subgrid than in the grid around it.
fn is_reversed(style: &ComputedValues, outer_style: &ComputedValues, axis: AbstractAxis) -> bool {
    axis == AbstractAxis::Inline &&
        style.writing_mode.is_bidi_ltr() != outer_style.writing_mode.is_bidi_ltr()
}

fn swap<T: Copy>(line: Line<T>) -> Line<T> {
    Line {
        start: line.end,
        end: line.start,
    }
}

impl TaffyItemBox {
    /// Calls the function with the grid that this item is, if it is one.
    pub(super) fn with_grid<T>(
        &self,
        callback: impl FnOnce(&TaffyContainer, &crate::layout_box_base::LayoutBoxBase) -> T,
    ) -> Option<T> {
        match &self.taffy_level_box {
            TaffyItemBoxInner::InFlowBox(context) => {
                Some(callback(context.grid_container()?, &context.base))
            },
            TaffyItemBoxInner::OutOfFlowAbsolutelyPositionedBox(_) => None,
        }
    }

    /// The axes in which this item of a grid is a subgrid.
    pub(super) fn subgridded_axes(&self) -> taffy::Size<bool> {
        let axes = subgridded_axes(&self.style);
        if (axes.width || axes.height) && self.with_grid(|_, _| ()).is_none() {
            return taffy::Size {
                width: false,
                height: false,
            };
        }
        axes
    }
}

impl TaffyContainer {
    /// What this grid gets from the one around it, if it is a subgrid.
    pub(super) fn inherited_tracks(&self) -> Option<Arc<InheritedTracks>> {
        let axes = subgridded_axes(&self.style);
        if !axes.width && !axes.height {
            return None;
        }
        let inherited = self.inherited_tracks.borrow();
        let inherited = inherited.as_ref()?;
        if inherited.axes() == axes {
            return Some(inherited.clone());
        }
        // The style has changed since the outer grid was laid out.
        let mut inherited = (**inherited).clone();
        inherited.columns.take_if(|_| !axes.width);
        inherited.rows.take_if(|_| !axes.height);
        Some(Arc::new(inherited))
    }

    /// Changes what this subgrid gets from the grid around it. An earlier layout of it cannot be
    /// used again if that makes a difference.
    fn change_inherited_tracks(
        &self,
        base: &crate::layout_box_base::LayoutBoxBase,
        change: impl FnOnce(&mut InheritedTracks),
    ) {
        let mut inherited = self.inherited_tracks.borrow_mut();
        let mut new = inherited.as_deref().cloned().unwrap_or_default();
        change(&mut new);
        if inherited.as_deref() != Some(&new) {
            *inherited = Some(Arc::new(new));
            base.forget_layout();
        }
    }
}

impl TaffyContainerContext<'_> {
    pub(super) fn place_subgrid_item(
        &mut self,
        index: usize,
        area: taffy::SubgridArea,
        column_names: &taffy::GridLineNames<Atom>,
        row_names: &taffy::GridLineNames<Atom>,
    ) {
        let child = self.source_child_nodes[index].borrow();
        let axes = child.subgridded_axes();
        let make_axis = |axis: AbstractAxis| {
            let (span, names) = match axis {
                AbstractAxis::Inline => (area.columns, column_names),
                AbstractAxis::Block => (area.rows, row_names),
            };
            let line_count = (span.end - span.start) as usize + 1;
            let mut lines: Vec<Vec<CustomIdent>> = (span.start..=span.end)
                .map(|line| match usize::try_from(line) {
                    Ok(line) => names.line(line).iter().cloned().map(CustomIdent).collect(),
                    Err(_) => Vec::new(),
                })
                .collect();

            // The part of a named area that is in the subgrid has the area's name there.
            if let GridTemplateAreas::Areas(areas) =
                &self.style.get_position().grid_template_areas
            {
                for named_area in areas.0.areas.iter() {
                    let range = match axis {
                        AbstractAxis::Inline => &named_area.columns,
                        AbstractAxis::Block => &named_area.rows,
                    };
                    let start = (range.start as i32 - 1).max(span.start as i32);
                    let end = (range.end as i32 - 1).min(span.end as i32);
                    if start < end {
                        let mut add = |line: i32, edge: &str| {
                            lines[(line - span.start as i32) as usize].push(CustomIdent(
                                Atom::from(format!("{}-{edge}", named_area.name)),
                            ))
                        };
                        add(start, "start");
                        add(end, "end");
                    }
                }
            }
            if is_reversed(&child.style, self.style, axis) {
                lines.reverse();
            }

            let own_names = own_line_names(&child.style, axis)
                .map(|names| expand_own_line_names(names, line_count))
                .unwrap_or_default();
            for (names, own_names) in lines.iter_mut().zip(own_names) {
                names.extend(own_names.iter().cloned());
            }
            lines
                .into_iter()
                .map(OwnedSlice::from)
                .collect::<Vec<_>>()
                .into()
        };

        child.with_grid(|container, base| {
            container.change_inherited_tracks(base, |inherited| {
                for (axis, is_subgridded) in [
                    (AbstractAxis::Inline, axes.width),
                    (AbstractAxis::Block, axes.height),
                ] {
                    let inherited = inherited.axis_mut(axis);
                    if !is_subgridded {
                        *inherited = None;
                        continue;
                    }
                    let names: LineNames = make_axis(axis);
                    let sizes = inherited
                        .take()
                        .filter(|old| old.names.len() == names.len())
                        .and_then(|old| old.sizes);
                    *inherited = Some(InheritedAxis { names, sizes });
                }
            })
        });
    }

    /// The items inside of a subgrid that size the tracks of this grid in this axis.
    pub(super) fn collect_subgrid_items(
        &mut self,
        index: usize,
        axis: AbstractAxis,
        gap: f32,
        other_size: Option<f32>,
    ) -> Vec<taffy::SubgridItem> {
        let child = self.source_child_nodes[index].borrow();
        let reversed = is_reversed(&child.style, self.style, axis);
        let mut items = Vec::new();
        collect_items(
            self.layout_context,
            &child,
            self.style,
            axis,
            gap,
            other_size,
            OuterMargins {
                edges: Line {
                    start: 0.0,
                    end: 0.0,
                },
                interior: 0.0,
            },
            &mut items,
        );
        let line_count = child
            .with_grid(|container, _| container.inherited_track_count(axis))
            .unwrap_or_default();
        drop(child);

        items
            .into_iter()
            .map(|item| taffy::SubgridItem {
                node: item.item.map(|item| {
                    self.items_of_subgrids.push(item);
                    let index = self.source_child_nodes.len() + self.items_of_subgrids.len() - 1;
                    taffy::NodeId::from(index)
                }),
                lines: if reversed {
                    swap(item.lines.map(|line| line_count - line))
                } else {
                    item.lines
                },
                extra_margin: item.extra_margin,
                other_size: item.other_size,
                align_items: item.align_items,
                justify_items: item.justify_items,
            })
            .collect()
    }

    /// Gives a subgrid the tracks that it spans.
    pub(super) fn set_tracks_of_subgrid(
        &mut self,
        index: usize,
        axis: AbstractAxis,
        lines: &[Line<f32>],
        area_width: f32,
    ) {
        let child = self.source_child_nodes[index].borrow();
        let reversed = is_reversed(&child.style, self.style, axis);
        let outer_style = self.style;
        child.with_grid(|container, base| {
            let (Some(first), Some(last)) = (lines.first(), lines.last()) else {
                return;
            };
            let edges = edges_of(container, outer_style, axis, Some(area_width));
            let content = Line {
                start: first.start + edges.start,
                end: last.end - edges.end,
            };
            let outer_gap = lines
                .get(1)
                .map_or(0.0, |second| (second.start - first.end).max(0.0));
            let content_size = (content.end - content.start).max(0.0);
            let gap = gap_of(&child.style, axis, outer_gap, content_size);

            // A gap of the subgrid has the same middle as the one of the outer grid, whatever its size.
            let gap = Au::from_f32_px(gap);
            let mut position = Au::zero();
            let mut tracks = Vec::with_capacity(lines.len());
            for (index, line) in lines.iter().enumerate() {
                let end = match lines.get(index + 1) {
                    Some(next) => {
                        (line.end + next.start) / 2.0 - gap.to_f32_px() / 2.0 - content.start
                    },
                    None => content.end - content.start,
                };
                // Rounds the places and not the sizes, so that no error adds up.
                let end = Au::from_f32_px(end).max(position);
                tracks.push(end - position);
                position = end + gap;
            }
            if reversed {
                tracks.reverse();
            }

            container.change_inherited_tracks(base, |inherited| {
                if let Some(inherited) = inherited.axis_mut(axis) &&
                    inherited.track_count() == tracks.len()
                {
                    inherited.sizes = Some(TrackSizes { tracks, gap });
                }
            });
        });
    }
}

impl TaffyContainer {
    fn inherited_track_count(&self, axis: AbstractAxis) -> u16 {
        self.inherited_tracks()
            .and_then(|inherited| {
                let mut inherited = (*inherited).clone();
                Some(inherited.axis_mut(axis).as_ref()?.track_count() as u16)
            })
            .unwrap_or_default()
    }
}

/// Collects the items in `subgrid`. Lines and margins count from the start of the subgrid.
#[expect(clippy::too_many_arguments)]
fn collect_items(
    layout_context: &LayoutContext,
    subgrid: &TaffyItemBox,
    outer_style: &ComputedValues,
    axis: AbstractAxis,
    outer_gap: f32,
    other_size: Option<f32>,
    outer: OuterMargins,
    result: &mut Vec<CollectedItem>,
) {
    subgrid.with_grid(|container, base| {
        let track_count = container.inherited_track_count(axis);
        if track_count == 0 {
            return;
        }
        // Measuring the height of what is inside takes the place of its last layout.
        if axis == AbstractAxis::Block {
            base.forget_layout();
        }

        // In the other direction, the grid around it counts from the other side.
        let outer_edges = if is_reversed(&container.style, outer_style, axis) {
            swap(outer.edges)
        } else {
            outer.edges
        };
        // `edges_of` counts as the outer grid does.
        let mut own_edges = edges_of(
            container,
            outer_style,
            axis,
            if axis == AbstractAxis::Block { other_size } else { None },
        );
        if is_reversed(&container.style, outer_style, axis) {
            own_edges = swap(own_edges);
        }
        let edges = Line {
            start: outer_edges.start + own_edges.start,
            end: outer_edges.end + own_edges.end,
        };
        let gap = gap_of(&container.style, axis, outer_gap, 0.0);
        let interior = outer.interior - (outer_gap - gap) / 2.0;

        let style = TaffyStyloStyle::new(
            &*container.style,
            container.fragment_flags,
            container.style.writing_mode,
        );
        let (align_items, justify_items) = (style.align_items(), style.justify_items());

        // Its edges count even where it is empty.
        let empty_items = if track_count == 1 {
            vec![(0, edges.start + edges.end)]
        } else {
            vec![(0, edges.start), (track_count - 1, edges.end)]
        };
        for (start, extra_margin) in empty_items {
            if extra_margin > 0.0 {
                result.push(CollectedItem {
                    item: None,
                    lines: Line {
                        start,
                        end: start + 1,
                    },
                    extra_margin,
                    other_size: None,
                    align_items,
                    justify_items,
                });
            }
        }

        let (purpose, content_width) = match axis {
            AbstractAxis::Inline => (Purpose::PlaceItems, None),
            AbstractAxis::Block => {
                let edges = edges_of(container, outer_style, AbstractAxis::Inline, other_size);
                let width = other_size.unwrap_or(0.0) - edges.start - edges.end;
                (Purpose::SizeColumns, Some(width.max(0.0)))
            },
        };
        let Some(info) = container.lay_out_for(purpose, layout_context, content_width) else {
            return;
        };

        let children = container.children.iter().filter(|child| {
            matches!(
                child.borrow().taffy_level_box,
                TaffyItemBoxInner::InFlowBox(_)
            )
        });
        for (child, place) in children.zip(&info.items) {
            let line_numbers = match axis {
                AbstractAxis::Inline => (place.column_start, place.column_end),
                AbstractAxis::Block => (place.row_start, place.row_end),
            };
            let last = track_count.saturating_sub(1);
            let start = (line_numbers.0 - 1).min(last);
            let end = (line_numbers.1 - 1).clamp(start + 1, track_count);
            let margins = Line {
                start: if start == 0 { edges.start } else { interior },
                end: if end == track_count {
                    edges.end
                } else {
                    interior
                },
            };
            let width = (axis == AbstractAxis::Block).then(|| {
                let columns = &info.columns.positions;
                let first = columns.get(place.column_start as usize - 1);
                let last = columns.get(place.column_end as usize - 2);
                match (first, last) {
                    (Some(first), Some(last)) => {
                        first.end.max(last.end) - first.start.min(last.start)
                    },
                    _ => 0.0,
                }
            });

            let child_box = child.borrow();
            let axes = child_box.subgridded_axes();
            let is_subgridded = match axis {
                AbstractAxis::Inline => axes.width,
                AbstractAxis::Block => axes.height,
            };
            if !is_subgridded {
                drop(child_box);
                result.push(CollectedItem {
                    item: Some(child.clone()),
                    lines: Line { start, end },
                    extra_margin: margins.start + margins.end,
                    other_size: width,
                    align_items,
                    justify_items,
                });
                continue;
            }

            let first_new = result.len();
            collect_items(
                layout_context,
                &child_box,
                &container.style,
                axis,
                gap,
                width,
                OuterMargins {
                    edges: margins,
                    interior,
                },
                result,
            );
            let reversed = is_reversed(&child_box.style, &container.style, axis);
            for item in &mut result[first_new..] {
                if reversed {
                    item.lines = swap(item.lines.map(|line| (end - start) - line));
                }
                item.lines = item.lines.map(|line| start + line);
            }
        }
    });
}
