//! `chrome.tabGroups`, and the functions of `chrome.tabs` that put tabs into groups and move them.
//!
//! Only extensions make groups. The user sees them as a line on their tabs, can drag tabs in and
//! out, and takes one out with the menu of a tab. Groups end with the browser.

use std::collections::HashMap;

use serde_json::{Value, json};
use servo::WebViewId;

use super::calls::answer;
use super::{Extensions, Installed, session};

const NO_GROUP: i64 = -1;

/// Chrome's names, the first one for those who do not choose.
pub const COLORS: [&str; 9] = [
    "grey", "blue", "red", "yellow", "green", "pink", "purple", "cyan", "orange",
];

const LONGEST_TITLE: usize = 200;

#[derive(Clone, Debug, PartialEq)]
struct Group {
    id: u64,
    window: u64,
    title: String,
    /// One of [`COLORS`].
    color: &'static str,
    is_collapsed: bool,
}

impl Group {
    fn describe(&self) -> Value {
        json!({
            "id": self.id,
            "windowId": self.window,
            "title": self.title,
            "color": self.color,
            "collapsed": self.is_collapsed,
            "shared": false,
        })
    }

    /// Returns whether it is another one now.
    fn change(&mut self, details: &Value) -> Result<bool, String> {
        let before = self.clone();
        let color = match &details["color"] {
            Value::Null => self.color,
            wanted => (COLORS.into_iter())
                .find(|color| *wanted == *color)
                .ok_or("Invalid color for a tab group.")?,
        };
        self.color = color;
        if let Some(title) = details["title"].as_str() {
            self.title = title.chars().take(LONGEST_TITLE).collect();
        }
        if let Some(is_collapsed) = details["collapsed"].as_bool() {
            self.is_collapsed = is_collapsed;
        }
        Ok(*self != before)
    }
}

/// How the strip shows that a tab is in a group.
#[derive(Clone, Debug, PartialEq)]
pub struct GroupLook {
    pub title: String,
    /// One of Chrome's names.
    pub color: &'static str,
}

/// Which tabs are together, by the numbers that scripts use.
#[derive(Default)]
pub(super) struct Groups {
    all: Vec<Group>,
    /// The group of each tab that is in one.
    of: HashMap<u64, u64>,
    last: u64,
}

impl Groups {
    fn add(&mut self, window: u64) -> u64 {
        if self.last == 0 {
            // Extensions keep these numbers, and must not take a new group for one of last time.
            self.last = (session::milliseconds() / 1000.0) as u64 % (1 << 30);
        }
        self.last += 1;
        self.all.push(Group {
            id: self.last,
            window,
            title: String::new(),
            color: COLORS[0],
            is_collapsed: false,
        });
        self.last
    }

    fn get(&self, id: u64) -> Option<&Group> {
        self.all.iter().find(|group| group.id == id)
    }

    /// Takes a group away if it has no tab any more.
    fn take_empty(&mut self, id: u64) -> Option<Group> {
        if self.of.values().any(|group| *group == id) {
            return None;
        }
        let index = self.all.iter().position(|group| group.id == id)?;
        Some(self.all.remove(index))
    }
}

/// Where a tab belongs that the user has dropped between two others: inside a group it is part of
/// it, and away from its own it is not.
fn group_at(
    own: Option<u64>,
    is_alone: bool,
    before: Option<u64>,
    after: Option<u64>,
) -> Option<u64> {
    if before.is_some() && before == after {
        return before;
    }
    own.filter(|_| is_alone || before == own || after == own)
}

impl Extensions {
    pub(super) fn group_of(&self, tab: u64) -> i64 {
        let groups = self.groups.borrow();
        groups.of.get(&tab).map_or(NO_GROUP, |id| *id as i64)
    }

    /// What to show on a tab. `key` is its number for the browser, see [`super::Tabs::key`].
    pub fn group_look(&self, page: Option<WebViewId>, key: u64) -> Option<GroupLook> {
        let groups = self.groups.borrow();
        if groups.all.is_empty() {
            return None;
        }
        let known = page.and_then(|page| self.tab_ids.borrow().get(&page).copied());
        let tab = known.or_else(|| self.kept_ids.borrow().get(&key).copied())?;
        let group = groups.get(*groups.of.get(&tab)?)?;
        Some(GroupLook {
            title: group.title.clone(),
            color: group.color,
        })
    }

    /// The user takes a tab out of its group.
    pub fn ungroup(&self, page: WebViewId) {
        let tab = self.tab_id(page);
        self.set_group(tab, None);
        self.move_out(tab);
    }

    /// A link in a tab has opened another one next to it, which goes into the same group.
    pub fn tab_opened(&self, from: WebViewId, tab: WebViewId) {
        let group = self.group_of(self.tab_id(from));
        if group != NO_GROUP {
            self.set_group(self.tab_id(tab), Some(group as u64));
        }
    }

    /// The user has dragged a tab to another place in its window.
    pub fn tab_dropped(&self, page: WebViewId, from: usize) {
        let tab = self.tab_id(page);
        let Some((window, index)) = self.place_of(tab) else {
            return;
        };
        if index == from {
            return;
        }
        self.fire_moved(tab, window, from, index);
        self.settle(tab);
    }

    /// Puts a tab that has moved into the group around it, or out of one that it is not at.
    fn settle(&self, tab: u64) {
        let (before, after) = self.beside(tab);
        let own = self.groups.borrow().of.get(&tab).copied();
        let is_alone = own.is_some_and(|own| self.members(own).len() == 1);
        self.set_group(tab, group_at(own, is_alone, before, after));
    }

    /// The tab is gone, or in another window.
    pub(super) fn leave_group(&self, tab: u64) {
        let group = self.groups.borrow_mut().of.remove(&tab);
        if let Some(group) = group {
            self.end_if_empty(group);
        }
    }

    /// The tabs of a window that have a page, by their place.
    fn tabs_in(&self, window: u64) -> Vec<u64> {
        let mut tabs: Vec<_> = (self.tabs().iter())
            .map(|tab| self.tab_id(tab.id()))
            .filter_map(|tab| Some((self.place_of(tab)?, tab)))
            .filter(|((its, _), _)| *its == window)
            .map(|((_, index), tab)| (index, tab))
            .collect();
        tabs.sort_unstable();
        tabs.into_iter().map(|(_, tab)| tab).collect()
    }

    /// The window of a tab, and its place there.
    fn place_of(&self, tab: u64) -> Option<(u64, usize)> {
        if let Some(empty) = (self.empty_tabs().iter()).find(|it| self.kept_id(it.key) == tab) {
            return Some((empty.window, empty.index));
        }
        let page = self.tab(tab).ok()?.id();
        match self.environment()?.tabs.place(page) {
            Some(place) => Some((place.window, place.index)),
            None => {
                let index = self.tabs().iter().position(|other| other.id() == page)?;
                Some((self.current_window(), index))
            }
        }
    }

    /// The groups of the tabs before and after one.
    fn beside(&self, tab: u64) -> (Option<u64>, Option<u64>) {
        let Some((window, _)) = self.place_of(tab) else {
            return (None, None);
        };
        let tabs = self.tabs_in(window);
        let Some(index) = tabs.iter().position(|other| *other == tab) else {
            return (None, None);
        };
        let groups = self.groups.borrow();
        let group = |index: Option<usize>| groups.of.get(tabs.get(index?)?).copied();
        (group(index.checked_sub(1)), group(Some(index + 1)))
    }

    /// The tabs of a group, by their place.
    fn members(&self, group: u64) -> Vec<(usize, u64)> {
        let tabs: Vec<u64> = {
            let groups = self.groups.borrow();
            let of_it = groups.of.iter().filter(|(_, of)| **of == group);
            of_it.map(|(tab, _)| *tab).collect()
        };
        let mut members: Vec<_> = (tabs.into_iter())
            .filter_map(|tab| Some((self.place_of(tab)?.1, tab)))
            .collect();
        members.sort_unstable();
        members
    }

    pub(super) fn set_group(&self, tab: u64, group: Option<u64>) {
        let before = {
            let of = &mut self.groups.borrow_mut().of;
            match group {
                Some(group) => of.insert(tab, group),
                None => of.remove(&tab),
            }
        };
        if before == group {
            return;
        }
        let id = group.map_or(NO_GROUP, |group| group as i64);
        if let Ok(page) = self.tab(tab) {
            self.tab_event(
                &page,
                "tabs.onUpdated",
                |tab, details| json!([tab, { "groupId": id }, details]),
            );
        }
        if let Some(before) = before {
            self.end_if_empty(before);
        }
        self.show_groups();
    }

    fn end_if_empty(&self, group: u64) {
        let ended = self.groups.borrow_mut().take_empty(group);
        if let Some(ended) = ended {
            self.fire_group("onRemoved", &ended);
        }
        self.show_groups();
    }

    fn show_groups(&self) {
        if let Some(environment) = self.environment() {
            environment.tabs.groups_changed();
        }
    }

    fn fire_group(&self, event: &str, group: &Group) {
        let (event, args) = (
            format!("tabGroups.{event}"),
            json!([group.describe()]).to_string(),
        );
        for installed in self.all().iter() {
            if installed.extension.may_call("tabGroups") {
                installed.fire(self, &event, &args);
            }
        }
    }

    fn fire_moved(&self, tab: u64, window: u64, from: usize, to: usize) {
        let args = json!([tab, { "windowId": window, "fromIndex": from, "toIndex": to }]);
        self.fire("tabs.onMoved", &args.to_string());
    }

    /// Puts a tab in another place of its window, as close to `to` as it can be.
    fn put_at(&self, tab: u64, to: usize) -> Result<(), String> {
        let (Ok(page), Some((window, from))) = (self.tab(tab), self.place_of(tab)) else {
            // One that has no page yet stays where it is.
            return Ok(());
        };
        let environment = self.environment().ok_or("There are no tabs.")?;
        environment.tabs.move_to(page.id(), to)?;
        if let Some((_, now)) = self.place_of(tab).filter(|(_, now)| *now != from) {
            self.fire_moved(tab, window, from, now);
        }
        Ok(())
    }

    /// Puts a tab right after another.
    fn put_after(&self, tab: u64, other: u64) -> Result<(), String> {
        let (Some((_, from)), Some((_, other))) = (self.place_of(tab), self.place_of(other)) else {
            return Ok(());
        };
        // It leaves a gap that the others close.
        let to = if from > other { other + 1 } else { other };
        if to == from {
            Ok(())
        } else {
            self.put_at(tab, to)
        }
    }

    /// A tab that is not in a group cannot stay between those of one.
    fn move_out(&self, tab: u64) {
        let (before, after) = self.beside(tab);
        let own = self.groups.borrow().of.get(&tab).copied();
        if let Some(group) = before.filter(|_| before == after && before != own)
            && let Some((_, last)) = self.members(group).last()
            && let Err(error) = self.put_after(tab, *last)
        {
            eprintln!("sanderling: could not move a tab out of a group: {error}");
        }
    }

    /// `chrome.tabs.group`.
    fn group_tabs(&self, options: &Value) -> Result<u64, String> {
        let tabs = tab_ids(&options["tabIds"])?;
        let mut windows = Vec::new();
        for tab in &tabs {
            let (window, _) =
                (self.place_of(*tab)).ok_or_else(|| format!("No tab with id: {tab}."))?;
            windows.push(window);
        }
        let wanted = &options["createProperties"];
        let existing = match &options["groupId"] {
            Value::Null => None,
            _ if !wanted.is_null() => {
                return Err("Cannot specify 'createProperties' along with a 'groupId'.".into());
            }
            id => Some(self.known_group(id)?),
        };
        let window = match (&existing, &wanted["windowId"]) {
            (Some(group), _) => group.window,
            (None, Value::Null) => windows[0],
            (None, id) if *id == -2 => self.current_window(),
            (None, id) => id.as_u64().ok_or("Invalid window id.")?,
        };
        if windows.iter().any(|other| *other != window) {
            return Err(
                "Sanderling cannot move tabs to another window for an extension yet.".into(),
            );
        }
        for tab in &tabs {
            if let Ok(page) = self.tab(*tab)
                && let Some(environment) = self.environment()
                && environment.tabs.is_pinned(page.id())
            {
                environment.tabs.set_pinned(page.id(), false)?;
            }
        }
        let mut last = existing
            .as_ref()
            .and_then(|group| self.members(group.id).last().map(|(_, tab)| *tab));
        let group = match &existing {
            Some(group) => group.id,
            None => {
                let id = self.groups.borrow_mut().add(window);
                let group = self.groups.borrow().get(id).cloned();
                self.fire_group("onCreated", &group.expect("it was just added"));
                id
            }
        };
        for tab in tabs {
            let is_in = self.group_of(tab) == group as i64;
            self.set_group(tab, Some(group));
            match last {
                // Those that are there stay in their order.
                Some(_) if is_in => continue,
                Some(last) => self.put_after(tab, last)?,
                None => self.move_out(tab),
            }
            last = Some(tab);
        }
        Ok(group)
    }

    fn known_group(&self, id: &Value) -> Result<Group, String> {
        let group = id
            .as_u64()
            .and_then(|id| self.groups.borrow().get(id).cloned());
        group.ok_or_else(|| format!("No group with id: {id}."))
    }
}

/// One number or a list of them, without doubles.
fn tab_ids(value: &Value) -> Result<Vec<u64>, String> {
    let all = value
        .as_array()
        .map_or(std::slice::from_ref(value), Vec::as_slice);
    let mut ids = Vec::new();
    for id in all {
        let id = id.as_u64().ok_or("Invalid tab id.")?;
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    match ids.is_empty() {
        true => Err("No tabs given.".into()),
        false => Ok(ids),
    }
}

impl Installed {
    /// The functions of `chrome.tabs` that change where tabs are.
    pub(super) fn arrange_tabs(
        &self,
        extensions: &Extensions,
        name: &str,
        args: &[Value],
    ) -> Result<Option<Value>, String> {
        let first = args.first().unwrap_or(&Value::Null);
        match name {
            "group" => answer(json!(extensions.group_tabs(first)?)),
            "ungroup" => {
                let tabs = tab_ids(first)?;
                for tab in &tabs {
                    if extensions.place_of(*tab).is_none() {
                        return Err(format!("No tab with id: {tab}."));
                    }
                }
                for tab in tabs {
                    extensions.set_group(tab, None);
                    extensions.move_out(tab);
                }
                Ok(None)
            }
            _ => {
                let tabs = tab_ids(first)?;
                let details = args.get(1).unwrap_or(&Value::Null);
                let index = details["index"].as_i64().ok_or("Invalid index.")?;
                let wanted = match &details["windowId"] {
                    Value::Null => None,
                    id if *id == -2 => Some(extensions.current_window()),
                    id => Some(id.as_u64().ok_or("Invalid window id.")?),
                };
                let mut moved = Vec::new();
                for (offset, tab) in tabs.into_iter().enumerate() {
                    let page = extensions.tab(tab)?;
                    let place = extensions.place_of(tab);
                    let (window, _) = place.ok_or("The tab has no place.")?;
                    if wanted.is_some_and(|wanted| wanted != window) {
                        return Err(
                            "Sanderling cannot move tabs to another window for an extension yet."
                                .into(),
                        );
                    }
                    // -1 is the end.
                    let to = usize::try_from(index).map_or(usize::MAX, |index| index + offset);
                    extensions.put_at(tab, to)?;
                    extensions.settle(tab);
                    moved.push(extensions.describe_tab(&page, &self.extension));
                }
                answer(match first.is_array() {
                    true => json!(moved),
                    false => moved.swap_remove(0),
                })
            }
        }
    }

    pub(super) fn call_tab_groups(
        &self,
        extensions: &Extensions,
        name: &str,
        args: &[Value],
    ) -> Result<Option<Value>, String> {
        let first = args.first().unwrap_or(&Value::Null);
        match name {
            "get" => answer(extensions.known_group(first)?.describe()),
            "query" => {
                let current = extensions.current_window();
                let all = extensions.groups.borrow().all.clone();
                let is_wanted = |group: &Value| {
                    let wanted = first.as_object().into_iter().flatten();
                    wanted.clone().all(|(name, wanted)| match name.as_str() {
                        "windowId" if *wanted == -2 => group["windowId"] == current,
                        "title" => wanted.as_str().is_none_or(|pattern| {
                            matches_title(pattern, group["title"].as_str().unwrap_or_default())
                        }),
                        _ => wanted.is_null() || group.get(name) == Some(wanted),
                    })
                };
                let all = all.iter().map(Group::describe);
                answer(all.filter(is_wanted).collect())
            }
            "update" => {
                let mut group = extensions.known_group(first)?;
                if group.change(args.get(1).unwrap_or(&Value::Null))? {
                    let mut groups = extensions.groups.borrow_mut();
                    let old = groups.all.iter_mut().find(|old| old.id == group.id);
                    *old.ok_or("The group is gone.")? = group.clone();
                    drop(groups);
                    extensions.fire_group("onUpdated", &group);
                    extensions.show_groups();
                }
                answer(group.describe())
            }
            "move" => {
                let group = extensions.known_group(first)?;
                let details = args.get(1).unwrap_or(&Value::Null);
                let index = details["index"].as_i64().ok_or("Invalid index.")?;
                let window = &details["windowId"];
                if !(window.is_null() || *window == group.window) {
                    return Err(
                        "Sanderling cannot move tabs to another window for an extension yet."
                            .into(),
                    );
                }
                let members = extensions.members(group.id);
                let count = extensions.tabs_in(group.window).len();
                let others = count.saturating_sub(members.len());
                let to = usize::try_from(index).map_or(others, |index| index.min(others));
                let first = members.first().map_or(0, |(place, _)| *place);
                // From the end that goes ahead, so that none has to pass another of the group.
                if to > first {
                    for (offset, (_, tab)) in members.iter().enumerate().rev() {
                        extensions.put_at(*tab, to + offset)?;
                    }
                } else {
                    for (offset, (_, tab)) in members.iter().enumerate() {
                        extensions.put_at(*tab, to + offset)?;
                    }
                }
                extensions.fire_group("onMoved", &group);
                answer(group.describe())
            }
            _ => Err(format!(
                "Sanderling does not support chrome.tabGroups.{name} yet."
            )),
        }
    }
}

/// A pattern in which `*` is for anything and `?` for one character.
fn matches_title(pattern: &str, title: &str) -> bool {
    let (pattern, title): (Vec<char>, Vec<char>) =
        (pattern.chars().collect(), title.chars().collect());
    let (mut at, mut seen) = (0, 0);
    // Where the last star is, and how much of the title it has taken.
    let mut star = None;
    while seen < title.len() {
        match pattern.get(at) {
            Some('*') => {
                star = Some((at, seen));
                at += 1;
            }
            Some(wanted) if *wanted == '?' || *wanted == title[seen] => {
                at += 1;
                seen += 1;
            }
            _ => match &mut star {
                Some((place, taken)) => {
                    *taken += 1;
                    (at, seen) = (*place + 1, *taken);
                }
                None => return false,
            },
        }
    }
    pattern[at..].iter().all(|rest| *rest == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_groups_end() {
        let mut groups = Groups::default();
        let one = groups.add(1);
        let other = groups.add(1);
        assert_ne!(one, other);
        groups.of.insert(5, one);
        assert_eq!(groups.take_empty(one), None);
        assert_eq!(groups.take_empty(other).map(|group| group.id), Some(other));
        groups.of.remove(&5);
        assert!(groups.take_empty(one).is_some());
        assert!(groups.all.is_empty());
    }

    #[test]
    fn groups_change() {
        let mut groups = Groups::default();
        groups.add(1);
        let group = &mut groups.all[0];
        assert_eq!(group.change(&json!({})), Ok(false));
        assert_eq!(
            group.change(&json!({ "title": "A", "color": "orange" })),
            Ok(true)
        );
        assert_eq!(group.change(&json!({ "title": "A" })), Ok(false));
        assert!(
            group
                .change(&json!({ "title": "B", "color": "black" }))
                .is_err()
        );
        assert_eq!((group.title.as_str(), group.color), ("A", "orange"));
    }

    #[test]
    fn dropped_tabs_find_their_group() {
        let (one, two) = (Some(1), Some(2));
        // Into one.
        assert_eq!(group_at(None, false, one, one), one);
        assert_eq!(group_at(two, false, one, one), one);
        // Next to one.
        assert_eq!(group_at(None, false, one, None), None);
        assert_eq!(group_at(None, false, one, two), None);
        // To the edge of its own, and away from it.
        assert_eq!(group_at(one, false, one, None), one);
        assert_eq!(group_at(one, false, two, None), None);
        assert_eq!(group_at(one, true, two, None), one);
    }

    #[test]
    fn titles_match() {
        assert!(matches_title("Claude", "Claude"));
        assert!(!matches_title("Claude", "Claude 2"));
        assert!(matches_title("*aude*", "Claude 2"));
        assert!(matches_title("C?a*2", "Claude 2"));
        assert!(!matches_title("C?a*3", "Claude 2"));
        assert!(matches_title("*", ""));
        assert!(!matches_title("?", ""));
    }
}
