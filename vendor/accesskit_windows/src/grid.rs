//! Added for Sanderling: the rows and columns of tables. Every node in them says where it is.

use accesskit::Role;
use accesskit_consumer::NodeRef;
use std::ops::Range;

use crate::filters::filter;

/// Where a cell is, and how far it goes.
pub(crate) struct Place {
    pub(crate) rows: Range<usize>,
    pub(crate) columns: Range<usize>,
}

pub(crate) fn number(count: usize) -> i32 {
    count.try_into().unwrap_or(i32::MAX)
}

pub(crate) fn is_grid(node: &NodeRef) -> bool {
    matches!(node.role(), Role::Table | Role::Grid | Role::TreeGrid)
}

fn is_cell(node: &NodeRef) -> bool {
    matches!(
        node.role(),
        Role::Cell | Role::GridCell | Role::ColumnHeader | Role::RowHeader
    )
}

pub(crate) fn place(node: &NodeRef) -> Option<Place> {
    if !is_cell(node) {
        return None;
    }
    let data = node.data();
    let range =
        |start: usize, span: Option<usize>| start..start.saturating_add(span.unwrap_or(1).max(1));
    Some(Place {
        rows: range(data.row_index()?, data.row_span()),
        columns: range(data.column_index()?, data.column_span()),
    })
}

pub(crate) fn containing_grid<'a>(node: &NodeRef<'a>) -> Option<NodeRef<'a>> {
    let mut parent = node.filtered_parent(&filter);
    while let Some(node) = parent {
        if is_grid(&node) {
            return Some(node);
        }
        parent = node.filtered_parent(&filter);
    }
    None
}

/// Those of this table, and not of tables in its cells. `goes_into` chooses the rows.
fn cells<'a>(
    grid: &NodeRef<'a>,
    goes_into: impl Fn(&NodeRef<'a>) -> bool,
) -> impl Iterator<Item = (NodeRef<'a>, Place)> {
    let mut waiting: Vec<_> = grid.filtered_children(filter).rev().collect();
    std::iter::from_fn(move || {
        loop {
            let node = waiting.pop()?;
            if let Some(place) = place(&node) {
                return Some((node, place));
            }
            if is_cell(&node) || is_grid(&node) || (node.role() == Role::Row && !goes_into(&node)) {
                continue;
            }
            waiting.extend(node.filtered_children(filter).rev());
        }
    })
}

pub(crate) fn cell_at<'a>(grid: &NodeRef<'a>, row: usize, column: usize) -> Option<NodeRef<'a>> {
    let is_there =
        |(_, place): &(_, Place)| place.rows.contains(&row) && place.columns.contains(&column);
    let in_row = cells(grid, |node| node.data().row_index() == Some(row)).find(is_there);
    // Or it reaches down from a row above.
    let cell = in_row.or_else(|| {
        let is_above = |node: &NodeRef| node.data().row_index().is_none_or(|index| index < row);
        cells(grid, is_above).find(is_there)
    });
    cell.map(|(node, _)| node)
}

pub(crate) fn row_count(grid: &NodeRef) -> i32 {
    let count = grid.data().row_count();
    number(count.unwrap_or_else(|| {
        let ends = cells(grid, |_| true).map(|(_, place)| place.rows.end);
        ends.max().unwrap_or(0)
    }))
}

pub(crate) fn column_count(grid: &NodeRef) -> i32 {
    let count = grid.data().column_count();
    number(count.unwrap_or_else(|| {
        let ends = cells(grid, |_| true).map(|(_, place)| place.columns.end);
        ends.max().unwrap_or(0)
    }))
}

pub(crate) fn headers<'a>(grid: &NodeRef<'a>, role: Role) -> Vec<NodeRef<'a>> {
    cells(grid, |_| true)
        .filter(|(node, _)| node.role() == role)
        .map(|(node, _)| node)
        .collect()
}

/// Those for one cell, which are in its row or in its column.
pub(crate) fn headers_of<'a>(cell: &NodeRef<'a>, role: Role) -> Vec<NodeRef<'a>> {
    let (Some(own), Some(grid)) = (place(cell), containing_grid(cell)) else {
        return Vec::new();
    };
    let meets =
        |one: &Range<usize>, other: &Range<usize>| one.start < other.end && other.start < one.end;
    cells(&grid, |_| true)
        .filter(|(node, place)| {
            node.role() == role
                && node.id() != cell.id()
                && match role {
                    Role::RowHeader => meets(&place.rows, &own.rows),
                    _ => meets(&place.columns, &own.columns),
                }
        })
        .map(|(node, _)| node)
        .collect()
}

#[cfg(test)]
mod tests {
    use accesskit::{Node, NodeId, TreeId, TreeInfo, TreeUpdate};
    use accesskit_consumer::Tree;

    use super::*;

    fn cell(role: Role, row: usize, column: usize, spans: (usize, usize)) -> Node {
        let mut node = Node::new(role);
        node.set_row_index(row);
        node.set_column_index(column);
        node.set_row_span(spans.0);
        node.set_column_span(spans.1);
        node
    }

    /// Two headers, then a cell that is two rows high, and a table in a cell.
    fn table() -> Tree {
        let with = |mut node: Node, children: &[u64]| {
            node.set_children(children.iter().map(|id| NodeId(*id)).collect::<Vec<_>>());
            node
        };
        let row = |index, children: &[u64]| {
            let mut node = with(Node::new(Role::Row), children);
            node.set_row_index(index);
            node
        };
        let nodes = vec![
            (1, with(Node::new(Role::Table), &[2, 3, 4])),
            (2, row(0, &[5, 6])),
            (3, with(Node::new(Role::RowGroup), &[7, 8])),
            (4, Node::new(Role::Caption)),
            (5, cell(Role::ColumnHeader, 0, 0, (1, 1))),
            (6, cell(Role::ColumnHeader, 0, 1, (1, 2))),
            (7, row(1, &[9, 10, 11])),
            (8, row(2, &[12, 13])),
            (9, cell(Role::RowHeader, 1, 0, (2, 1))),
            (10, cell(Role::Cell, 1, 1, (1, 1))),
            (11, cell(Role::Cell, 1, 2, (1, 1))),
            (12, cell(Role::Cell, 2, 1, (1, 1))),
            (13, with(cell(Role::Cell, 2, 2, (1, 1)), &[14])),
            (14, with(Node::new(Role::Table), &[15])),
            (15, row(0, &[16])),
            (16, cell(Role::ColumnHeader, 0, 0, (1, 1))),
        ];
        let update = TreeUpdate {
            nodes: nodes
                .into_iter()
                .map(|(id, node)| (NodeId(id), node))
                .collect(),
            tree: Some(TreeInfo::new(NodeId(1))),
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
        };
        Tree::new(update, true)
    }

    fn numbers(nodes: Vec<NodeRef<'_>>) -> Vec<u64> {
        nodes.iter().map(|node| node.locate().0.0).collect()
    }

    #[test]
    fn cells_by_place() {
        let tree = table();
        let root = tree.state().root();
        assert!(is_grid(&root));
        assert_eq!((row_count(&root), column_count(&root)), (3, 3));
        let at = |row, column| cell_at(&root, row, column).map(|cell| cell.locate().0.0);
        assert_eq!(at(0, 2), Some(6));
        assert_eq!(at(2, 0), Some(9));
        assert_eq!(at(2, 2), Some(13));
        assert_eq!((at(3, 0), at(0, 3)), (None, None));
    }

    #[test]
    fn headers_of_cells() {
        let tree = table();
        let root = tree.state().root();
        assert_eq!(numbers(headers(&root, Role::ColumnHeader)), [5, 6]);
        assert_eq!(numbers(headers(&root, Role::RowHeader)), [9]);
        let last = cell_at(&root, 2, 2).unwrap();
        assert_eq!(numbers(headers_of(&last, Role::ColumnHeader)), [6]);
        assert_eq!(numbers(headers_of(&last, Role::RowHeader)), [9]);
        // That of the table in there has its own.
        let inner = last.filtered_children(filter).next().unwrap();
        let header = cell_at(&inner, 0, 0).unwrap();
        assert_eq!(containing_grid(&header).unwrap().id(), inner.id());
        assert!(headers_of(&header, Role::ColumnHeader).is_empty());
    }
}
