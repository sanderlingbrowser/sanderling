/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: what depends on more than one element. That is the names and descriptions
//! by <https://w3c.github.io/accname/>, and the places of cells in tables and of items in lists.
//!
//! It runs once the tree is up to date, for all nodes with a change in them, and for those that can
//! be named by another element.

use accesskit::{NodeId, Role};
use rustc_hash::{FxHashMap, FxHashSet};

use super::accessibility_node::AccessibilityNode;
use super::accessibility_tree::{AccessibilityTree, AccessibilityUpdate};
use super::properties::{is_field, one_line};
use crate::ArcRefCell;

type Shared = ArcRefCell<AccessibilityNode>;

/// Names longer than this are of no use to anybody.
const LONGEST: usize = 2000;
const DEEPEST: usize = 200;
/// More than any real table has. A cell can claim to be as wide as it likes.
const MOST_COLUMNS: usize = 1000;
const MOST_ROWS: usize = 65534;

/// Who names whom.
#[derive(Debug, Default)]
pub(super) struct NameIndex {
    ids: FxHashMap<(usize, String), NodeId>,
    /// Those that can be named by other elements.
    dependent: FxHashSet<NodeId>,
    /// The `<label>`s of each field.
    labels: FxHashMap<NodeId, Vec<NodeId>>,
}

impl AccessibilityTree {
    pub(super) fn update_names(&mut self, update: &mut AccessibilityUpdate) {
        let mut due = update.take_names_due();
        if update.has_new_names() {
            self.names = self.name_index();
        }
        if due.is_empty() {
            return;
        }
        due.extend(self.names.dependent.iter().copied());
        let nodes: Vec<Shared> = due.iter().filter_map(|id| self.node_for_id(*id)).collect();
        for shared in &nodes {
            let role = shared.borrow().role();
            match role {
                Role::Table | Role::Grid | Role::TreeGrid => number_cells(shared, update),
                Role::List | Role::ListBox | Role::TabList | Role::RadioGroup | Role::Menu |
                Role::MenuBar | Role::Tree => number_items(shared, update),
                _ => {},
            }
            if role == Role::TextRun {
                continue;
            }
            let (name, is_from_title) = self.name_of(shared);
            let description = self.description_of(shared, is_from_title);
            let contents = value_from_contents(shared);
            let mut node = shared.borrow_mut();
            node.set_name(name.as_deref());
            node.set_description(description.as_deref());
            if let Some(contents) = contents {
                let _ = node.set_value(&contents);
            }
            if node.dirty_state().updated() {
                update.add(&mut node);
            }
        }
    }

    fn name_index(&self) -> NameIndex {
        let mut index = NameIndex::default();
        let Some(root) = self.root() else {
            return index;
        };
        // In the order of the page, as the first one with an id counts.
        let mut labels = Vec::new();
        for_all(&root, &mut |shared| {
            let node = shared.borrow();
            let names = node.names();
            if let Some(id) = &names.id {
                index
                    .ids
                    .entry((names.scope, id.clone()))
                    .or_insert(node.id());
            }
            if names.is_labelable ||
                !names.labelled_by.is_empty() ||
                !names.described_by.is_empty()
            {
                index.dependent.insert(node.id());
            }
            if let Some(target) = &names.label_for {
                labels.push((shared.clone(), names.scope, target.clone()));
            }
        });
        for (label, scope, target) in labels {
            let field = match target {
                Some(id) => index.ids.get(&(scope, id)).copied(),
                None => first(&label, &|node| node.names().is_labelable),
            };
            if let Some(field) = field.filter(|field| index.dependent.contains(field)) {
                let id = label.borrow().id();
                index.labels.entry(field).or_default().push(id);
            }
        }
        index
    }

    /// The nodes with these ids, as far as there are any.
    pub(super) fn named(&self, scope: usize, ids: &[String]) -> Vec<Shared> {
        ids.iter()
            .filter_map(|id| self.names.ids.get(&(scope, id.clone())))
            .filter_map(|id| self.node_for_id(*id))
            .collect()
    }

    fn texts_of(&self, scope: usize, ids: &[String]) -> Option<String> {
        let texts = self.named(scope, ids).into_iter().map(|shared| {
            let mut text = Text::default();
            // Also of something that is not on the screen.
            text.add(&shared, true, true, 0);
            text.finish()
        });
        not_empty(&texts.collect::<Vec<_>>().join(" "))
    }

    /// The name, and whether it is only the title.
    fn name_of(&self, shared: &Shared) -> (Option<String>, bool) {
        let node = shared.borrow();
        let names = node.names();
        if !names.labelled_by.is_empty() &&
            let Some(text) = self.texts_of(names.scope, &names.labelled_by)
        {
            return (Some(text), false);
        }
        if let Some(label) = names.aria_label.clone().or_else(|| names.own.clone()) {
            return (Some(label), false);
        }
        if let Some(labels) = self.names.labels.get(&node.id()) {
            let texts = labels.iter().filter_map(|id| self.node_for_id(*id)).map(|label| {
                let mut text = Text {
                    // The field is in there, and does not name itself.
                    without: Some(node.id()),
                    ..Text::default()
                };
                text.add(&label, true, false, 0);
                text.finish()
            });
            if let Some(text) = not_empty(&texts.collect::<Vec<_>>().join(" ")) {
                return (Some(text), false);
            }
        }
        let part = match node.html_tag() {
            Some("fieldset") => Some(Role::Legend),
            Some("table") => Some(Role::Caption),
            Some("figure") => Some(Role::FigureCaption),
            _ => None,
        };
        if let Some(role) = part &&
            let Some(part) = first(shared, &|node| node.role() == role) &&
            let Some(part) = self.node_for_id(part)
        {
            let mut text = Text::default();
            text.add(&part, true, false, 0);
            if let Some(text) = not_empty(&text.finish()) {
                return (Some(text), false);
            }
        }
        if is_named_by_contents(node.role()) {
            let mut text = Text::default();
            for child in node.children() {
                text.add(child, false, false, 0);
            }
            if let Some(text) = not_empty(&text.finish()) {
                return (Some(text), false);
            }
        }
        if let Some(title) = names.title.clone() {
            return (Some(title), true);
        }
        // Better than nothing.
        (names.placeholder.clone(), false)
    }

    fn description_of(&self, shared: &Shared, is_title_used: bool) -> Option<String> {
        let node = shared.borrow();
        let names = node.names();
        self.texts_of(names.scope, &names.described_by)
            .or_else(|| names.aria_description.clone())
            .or_else(|| names.title.clone().filter(|_| !is_title_used))
    }
}

/// Puts the words within an element together.
#[derive(Default)]
struct Text {
    text: String,
    without: Option<NodeId>,
}

impl Text {
    /// `is_start` is for the element that was asked for, `with_hidden` for what is not on the screen.
    fn add(&mut self, shared: &Shared, is_start: bool, with_hidden: bool, depth: usize) {
        if self.text.len() > LONGEST || depth > DEEPEST {
            return;
        }
        let node = shared.borrow();
        if self.without == Some(node.id()) || (node.is_hidden() && !with_hidden) {
            return;
        }
        if node.role() == Role::TextRun {
            if let Some(text) = node.value().or(node.unshown_text().filter(|_| with_hidden)) {
                self.text.push_str(text);
            }
            return;
        }
        let names = node.names();
        let is_apart = names.is_block || node.html_tag() == Some("br");
        if is_apart {
            self.text.push(' ');
        }
        let own = (names.aria_label.as_ref())
            .or(names.own.as_ref())
            .or(names.value.as_ref().filter(|_| !is_start));
        if let Some(own) = own {
            self.text.push(' ');
            self.text.push_str(own);
            self.text.push(' ');
        } else {
            let before = self.text.len();
            for child in node.children() {
                self.add(child, false, with_hidden, depth + 1);
            }
            if self.text[before..].trim().is_empty() &&
                let Some(title) = &names.title
            {
                self.text.push(' ');
                self.text.push_str(title);
            }
        }
        if is_apart {
            self.text.push(' ');
        }
    }

    fn finish(self) -> String {
        let mut text = one_line(&self.text);
        if text.len() > LONGEST {
            text.truncate(text.floor_char_boundary(LONGEST));
        }
        text
    }
}

fn not_empty(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// <https://w3c.github.io/aria/#namefromcontent>, and those that would have no name otherwise.
fn is_named_by_contents(role: Role) -> bool {
    matches!(
        role,
        Role::Button |
            Role::Cell |
            Role::CheckBox |
            Role::ColumnHeader |
            Role::DisclosureTriangle |
            Role::GridCell |
            Role::Heading |
            Role::Link |
            Role::ListBoxOption |
            Role::MenuItem |
            Role::MenuItemCheckBox |
            Role::MenuItemRadio |
            Role::RadioButton |
            Role::RowHeader |
            Role::Switch |
            Role::Tab |
            Role::Tooltip |
            Role::TreeItem
    )
}

/// What a box for text or a list contains that is made of other elements.
fn value_from_contents(shared: &Shared) -> Option<String> {
    let node = shared.borrow();
    let is_native = matches!(node.html_tag(), Some("input" | "textarea" | "select"));
    if is_native || !(is_field(node.role()) || node.role() == Role::ComboBox) {
        return None;
    }
    let mut text = Text::default();
    for child in node.children() {
        text.add(child, false, false, 0);
    }
    Some(text.finish())
}

fn for_all(root: &Shared, visit: &mut impl FnMut(&Shared)) {
    let mut waiting = vec![root.clone()];
    while let Some(shared) = waiting.pop() {
        visit(&shared);
        waiting.extend(shared.borrow().children().rev().cloned());
    }
}

/// The first one in there, without itself.
fn first(root: &Shared, is_it: &dyn Fn(&AccessibilityNode) -> bool) -> Option<NodeId> {
    let mut waiting: Vec<Shared> = root.borrow().children().rev().cloned().collect();
    while let Some(shared) = waiting.pop() {
        let node = shared.borrow();
        if is_it(&node) {
            return Some(node.id());
        }
        waiting.extend(node.children().rev().cloned());
    }
    None
}

/// Those with one of the roles in there, but not what is in them, nor what is in `ends`.
fn parts(root: &Shared, roles: &[Role], ends: &[Role]) -> Vec<Shared> {
    let mut found = Vec::new();
    let mut waiting: Vec<Shared> = root.borrow().children().rev().cloned().collect();
    while let Some(shared) = waiting.pop() {
        let node = shared.borrow();
        if node.is_hidden() || ends.contains(&node.role()) {
            continue;
        }
        if roles.contains(&node.role()) {
            found.push(shared.clone());
        } else {
            waiting.extend(node.children().rev().cloned());
        }
    }
    found
}

fn number_cells(table: &Shared, update: &mut AccessibilityUpdate) {
    const TABLES: [Role; 3] = [Role::Table, Role::Grid, Role::TreeGrid];
    const CELLS: [Role; 4] = [Role::Cell, Role::GridCell, Role::ColumnHeader, Role::RowHeader];
    let rows = parts(table, &[Role::Row], &TABLES);
    let mut columns = 0;
    // How many more rows each column is taken by a cell from above.
    let mut taken: Vec<usize> = Vec::new();
    for (row_index, row) in rows.iter().enumerate() {
        let mut column = 0;
        for cell in parts(row, &CELLS, &TABLES) {
            while taken.get(column).is_some_and(|rows| *rows > 0) {
                column += 1;
            }
            let mut cell = cell.borrow_mut();
            let (row_span, column_span) = cell.spans();
            let end = (column + column_span).min(MOST_COLUMNS);
            if taken.len() < end {
                taken.resize(end, 0);
            }
            taken[column.min(end)..end].fill(row_span.min(MOST_ROWS));
            cell.set_place_in_table(row_index, column);
            if cell.dirty_state().updated() {
                update.add(&mut cell);
            }
            column = end;
            columns = columns.max(end);
        }
        let mut row = row.borrow_mut();
        row.set_row(row_index);
        if row.dirty_state().updated() {
            update.add(&mut row);
        }
        taken.iter_mut().for_each(|rows| *rows = rows.saturating_sub(1));
    }
    let mut table = table.borrow_mut();
    table.set_table_size(rows.len(), columns);
    if table.dirty_state().updated() {
        update.add(&mut table);
    }
}

fn number_items(list: &Shared, update: &mut AccessibilityUpdate) {
    let role = list.borrow().role();
    let (items, ends): (&[Role], &[Role]) = match role {
        Role::ListBox => (&[Role::ListBoxOption], &[]),
        Role::TabList => (&[Role::Tab], &[]),
        Role::RadioGroup => (&[Role::RadioButton], &[]),
        Role::Menu | Role::MenuBar => (
            &[Role::MenuItem, Role::MenuItemCheckBox, Role::MenuItemRadio],
            &[Role::Menu],
        ),
        Role::Tree => (&[Role::TreeItem], &[]),
        _ => (&[Role::ListItem], &[Role::List]),
    };
    let items = parts(list, items, ends);
    let count = items.len();
    for (index, item) in items.iter().enumerate() {
        let mut item = item.borrow_mut();
        item.set_place_in_list(index, count);
        if item.dirty_state().updated() {
            update.add(&mut item);
        }
    }
    let mut list = list.borrow_mut();
    list.set_list_size(count);
    if list.dirty_state().updated() {
        update.add(&mut list);
    }
}
