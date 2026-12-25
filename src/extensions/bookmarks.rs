//! `chrome.bookmarks`: the user's bookmarks, as extensions see them.
//!
//! The browser keeps bookmarks without ids, but extensions need some that stay the same. So this
//! has its own copy with ids, and compares it with the browser's after every change. What is
//! different becomes the events that extensions get, whoever made the change.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::hash::Hash;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::session::milliseconds;
use super::storage::write_whole;

const ROOT: u64 = 0;
/// The same ids as in Chrome.
const BAR: u64 = 1;
const OTHER: u64 = 2;
/// How deep folders can be. The browser has a limit of its own, which is not larger.
const DEEPEST: usize = 38;

/// A bookmark or folder, as the browser has it.
#[derive(Clone, Debug, PartialEq)]
pub struct BookmarkItem {
    pub title: String,
    /// None for a folder.
    pub url: Option<String>,
    pub children: Vec<BookmarkItem>,
}

/// What an extension has done. The browser is to do the same. A place is the way to it: 0 for the
/// bar or 1 for the other bookmarks, and then the index in each folder.
#[derive(Clone, Debug, PartialEq)]
pub enum BookmarkChange {
    Insert {
        /// Where it is afterwards.
        place: Vec<usize>,
        item: BookmarkItem,
    },
    Edit {
        place: Vec<usize>,
        title: String,
        url: Option<String>,
    },
    /// Takes it from one place and puts it in another, as that is without it.
    Move {
        from: Vec<usize>,
        to: Vec<usize>,
    },
    Remove {
        place: Vec<usize>,
    },
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct Node {
    id: u64,
    title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    /// In milliseconds since 1970.
    added: f64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    children: Vec<Node>,
}

#[derive(Deserialize, Serialize)]
struct Saved {
    next_id: u64,
    root: Node,
}

/// The name of an event of `chrome.bookmarks`, and its arguments.
pub type Event = (&'static str, Value);

pub struct Bookmarks {
    path: PathBuf,
    next_id: u64,
    root: Node,
    /// Whether the browser has said what there is.
    pub is_known: bool,
    changes: Vec<BookmarkChange>,
}

impl Bookmarks {
    pub fn open(path: &Path) -> Self {
        let saved = std::fs::read(path)
            .ok()
            .and_then(|json| serde_json::from_slice::<Saved>(&json).ok())
            .filter(|saved| saved.root.children.len() == 2);
        // Without the file, everything gets new ids.
        let saved = saved.unwrap_or_else(|| {
            let folder = |id, title: &str| Node {
                id,
                title: title.into(),
                ..Node::default()
            };
            let mut root = folder(ROOT, "");
            root.children = vec![
                folder(BAR, "Bookmarks bar"),
                folder(OTHER, "Other bookmarks"),
            ];
            Saved { next_id: 3, root }
        });
        Self {
            path: path.to_owned(),
            next_id: saved.next_id,
            root: saved.root,
            is_known: false,
            changes: Vec::new(),
        }
    }

    /// What the browser has to do because of the calls so far.
    pub fn take_changes(&mut self) -> Vec<BookmarkChange> {
        std::mem::take(&mut self.changes)
    }

    fn save(&self) {
        let saved = Saved {
            next_id: self.next_id,
            root: self.root.clone(),
        };
        let written = serde_json::to_vec(&saved)
            .map_err(std::io::Error::from)
            .and_then(|json| write_whole(&self.path, &json));
        if let Err(error) = written {
            eprintln!("sanderling: could not save the ids of the bookmarks: {error}");
        }
    }

    /// Takes the browser's bookmarks as they are now, and returns what is different.
    pub fn update(&mut self, bar: Vec<BookmarkItem>, other: Vec<BookmarkItem>) -> Vec<Event> {
        let mut old = Vec::new();
        for folder in &mut self.root.children {
            for (index, node) in std::mem::take(&mut folder.children).into_iter().enumerate() {
                node.scatter(folder.id, index, &mut old);
            }
        }
        let is_first = !self.is_known;
        self.is_known = true;
        let mut new = Vec::new();
        for (parent, items) in [(BAR, bar), (OTHER, other)] {
            scatter(items, Parent::Known(parent), &mut new);
        }
        let ids = find_ids(&new, &old);
        let mut events = self.compare(&new, &ids, &old);
        let removed: Vec<_> = {
            let used: HashSet<u64> = ids.into_iter().collect();
            old.iter()
                .filter(|old| !used.contains(&old.node.id))
                .collect()
        };
        let removed_ids: HashSet<u64> = removed.iter().map(|old| old.node.id).collect();
        for old in removed {
            // Chrome tells only about the topmost.
            if removed_ids.contains(&old.parent) {
                continue;
            }
            let parent = old.parent.to_string();
            let info = json!({
                "parentId": parent,
                "index": old.index,
                "node": old.node.describe(Some((&parent, old.index)), false),
            });
            let id = old.node.id.to_string();
            events.push(("bookmarks.onRemoved", json!([id, info])));
        }
        if !events.is_empty() {
            self.save();
        }
        // Nobody has asked for the bookmarks of the last time yet.
        if is_first {
            events.clear();
        }
        events
    }

    /// Puts the new items where they belong, with an id for each. Returns the events for those that
    /// are new, changed or elsewhere.
    fn compare(&mut self, new: &[New], found: &[u64], old: &[Old]) -> Vec<Event> {
        let old: HashMap<u64, &Old> = old.iter().map(|old| (old.node.id, old)).collect();
        let mut events = Vec::new();
        // The place of each, and the old indexes of those that were in the same folder before.
        let mut places: Vec<Vec<usize>> = Vec::new();
        let mut ids: Vec<u64> = Vec::new();
        let mut stayed: BTreeMap<u64, Vec<(usize, usize)>> = BTreeMap::new();
        for (number, item) in new.iter().enumerate() {
            let (parent, folder) = match item.parent {
                Parent::Known(BAR) => (BAR, vec![0]),
                Parent::Known(_) => (OTHER, vec![1]),
                Parent::New(number) => (ids[number], places[number].clone()),
            };
            let before = old.get(&found[number]);
            let id = match before {
                Some(old) => old.node.id,
                None => {
                    self.next_id += 1;
                    self.next_id - 1
                }
            };
            let place = [&*folder, &[item.index]].concat();
            let node = Node {
                id,
                title: item.title.clone(),
                url: item.url.clone(),
                added: before.map_or_else(|| milliseconds().floor(), |old| old.node.added),
                children: Vec::new(),
            };
            match before {
                None => {
                    let node = node.describe(Some((&parent.to_string(), item.index)), false);
                    events.push(("bookmarks.onCreated", json!([id.to_string(), node])));
                }
                Some(old) => {
                    if (&old.node.title, &old.node.url) != (&node.title, &node.url) {
                        events.push(node.changed());
                    }
                    if old.parent == parent {
                        stayed.entry(parent).or_default().push((number, old.index));
                    } else {
                        events.push(moved(id, parent, item.index, old));
                    }
                }
            }
            self.node_mut(&folder).children.push(node);
            places.push(place);
            ids.push(id);
        }
        for (parent, items) in stayed {
            let indexes: Vec<usize> = items.iter().map(|(_, index)| *index).collect();
            let in_order = longest_rising(&indexes);
            for (place, (number, _)) in items.into_iter().enumerate() {
                if !in_order.contains(&place) {
                    let id = ids[number];
                    events.push(moved(id, parent, new[number].index, old[&id]));
                }
            }
        }
        events
    }

    /// Carries out `chrome.bookmarks.{name}(...args)`.
    pub fn call(&mut self, name: &str, args: &[Value]) -> Result<(Value, Vec<Event>), String> {
        if !self.is_known {
            return Err("The bookmarks are not there yet.".into());
        }
        let first = args.first().unwrap_or(&Value::Null);
        let second = args.get(1).unwrap_or(&Value::Null);
        let answer = match name {
            "getTree" => json!([self.root.describe(None, true)]),
            "getSubTree" => json!([self.describe(&self.find(first)?, true)]),
            "get" => {
                let ids = match first {
                    Value::Array(ids) => ids.iter().collect(),
                    id => vec![id],
                };
                let nodes: Result<Vec<_>, String> = ids
                    .into_iter()
                    .map(|id| Ok(self.describe(&self.find(id)?, false)))
                    .collect();
                json!(nodes?)
            }
            "getChildren" => {
                let place = self.find(first)?;
                let children = 0..self.node(&place).children.len();
                children
                    .map(|index| self.describe(&[&*place, &[index]].concat(), false))
                    .collect()
            }
            "getRecent" => {
                let count = first.as_u64().filter(|count| *count > 0);
                let count = count.ok_or("The number must be at least 1.")?;
                let mut places = self.places(|node| node.url.is_some());
                places.sort_by(|a, b| self.node(b).added.total_cmp(&self.node(a).added));
                places.truncate(usize::try_from(count).unwrap_or(usize::MAX));
                self.describe_all(&places)
            }
            "search" => {
                let query = Query::new(first)?;
                let places = self.places(|node| node.id > OTHER && query.matches(node));
                self.describe_all(&places)
            }
            "create" => return self.create(first),
            "update" => return self.edit(first, second),
            "move" => return self.relocate(first, second),
            "remove" => return self.remove(first, false),
            "removeTree" => return self.remove(first, true),
            _ => return Err(format!("There is no bookmarks.{name}.")),
        };
        Ok((answer, Vec::new()))
    }

    fn create(&mut self, details: &Value) -> Result<(Value, Vec<Event>), String> {
        let default = json!(OTHER.to_string());
        let parent = Some(&details["parentId"]).filter(|id| !id.is_null());
        let folder = self.folder(parent.unwrap_or(&default))?;
        let index = index(&details["index"], self.node(&folder).children.len())?;
        let title = details["title"].as_str().unwrap_or_default().to_owned();
        let url = details["url"].as_str().map(valid_url).transpose()?;
        if folder.len() >= DEEPEST {
            return Err("There are too many folders inside each other.".into());
        }
        let node = Node {
            id: self.next_id,
            title: title.clone(),
            url: url.clone(),
            added: milliseconds().floor(),
            children: Vec::new(),
        };
        self.next_id += 1;
        let id = node.id.to_string();
        self.node_mut(&folder).children.insert(index, node);
        let place = [&*folder, &[index]].concat();
        let node = self.describe(&place, false);
        self.changed(BookmarkChange::Insert {
            place,
            item: BookmarkItem {
                title,
                url,
                children: Vec::new(),
            },
        });
        let event = ("bookmarks.onCreated", json!([id, node]));
        Ok((node, vec![event]))
    }

    fn edit(&mut self, id: &Value, changes: &Value) -> Result<(Value, Vec<Event>), String> {
        let place = self.changeable(id)?;
        let node = self.node(&place);
        let title = changes["title"].as_str().unwrap_or(&node.title).to_owned();
        let url = match changes["url"].as_str() {
            Some(_) if node.url.is_none() => return Err("Can't set URL of a folder.".into()),
            Some(url) => Some(valid_url(url)?),
            None => node.url.clone(),
        };
        let mut events = Vec::new();
        if title != node.title || url != node.url {
            let node = self.node_mut(&place);
            node.title = title.clone();
            node.url = url.clone();
            events.push(node.changed());
            self.changed(BookmarkChange::Edit {
                place: place.clone(),
                title,
                url,
            });
        }
        Ok((self.describe(&place, false), events))
    }

    fn relocate(&mut self, id: &Value, to: &Value) -> Result<(Value, Vec<Event>), String> {
        let from = self.changeable(id)?;
        let (old_index, old_folder) = from.split_last().ok_or("Not a bookmark.")?;
        let mut folder = match &to["parentId"] {
            Value::Null => old_folder.to_vec(),
            id => self.folder(id)?,
        };
        if folder.starts_with(&from) {
            return Err("Can't move a folder to itself or its descendant.".into());
        }
        let node = self.node(&from);
        if folder.len() + node.depth() > DEEPEST {
            return Err("There are too many folders inside each other.".into());
        }
        let count = self.node(&folder).children.len();
        // Chrome counts as if it were still in its old place.
        let mut index = index(&to["index"], count)?;
        if folder == old_folder {
            index -= usize::from(index > *old_index);
        } else if folder.starts_with(old_folder) {
            let step = &mut folder[old_folder.len()];
            *step -= usize::from(*step > *old_index);
        }
        let id = node.id.to_string();
        let old_parent = self.node(old_folder).id.to_string();
        let node = self.node_mut(old_folder).children.remove(*old_index);
        self.node_mut(&folder).children.insert(index, node);
        let place = [&*folder, &[index]].concat();
        let mut events = Vec::new();
        if place != from {
            let info = json!({
                "parentId": self.node(&folder).id.to_string(),
                "index": index,
                "oldParentId": old_parent,
                "oldIndex": old_index,
            });
            events.push(("bookmarks.onMoved", json!([id, info])));
            self.changed(BookmarkChange::Move {
                from: from.clone(),
                to: place.clone(),
            });
        }
        Ok((self.describe(&place, false), events))
    }

    fn remove(&mut self, id: &Value, with_children: bool) -> Result<(Value, Vec<Event>), String> {
        let place = self.changeable(id)?;
        if !with_children && !self.node(&place).children.is_empty() {
            return Err("Can't remove non-empty folder (use recursive to force).".into());
        }
        let node = self.describe(&place, false);
        let (index, folder) = place.split_last().ok_or("Not a bookmark.")?;
        self.node_mut(folder).children.remove(*index);
        let info = json!({ "parentId": node["parentId"], "index": index, "node": node });
        let event = ("bookmarks.onRemoved", json!([node["id"], info]));
        self.changed(BookmarkChange::Remove {
            place: place.clone(),
        });
        Ok((Value::Null, vec![event]))
    }

    fn changed(&mut self, change: BookmarkChange) {
        self.changes.push(change);
        self.save();
    }

    // Places are the index in each folder, from the root on.

    fn node(&self, place: &[usize]) -> &Node {
        place.iter().fold(&self.root, |node, i| &node.children[*i])
    }

    fn node_mut(&mut self, place: &[usize]) -> &mut Node {
        place
            .iter()
            .fold(&mut self.root, |node, i| &mut node.children[*i])
    }

    /// Breadth first, which is about the order of importance.
    fn places(&self, is_wanted: impl Fn(&Node) -> bool) -> Vec<Vec<usize>> {
        let mut found = Vec::new();
        let mut waiting = VecDeque::from([(Vec::new(), &self.root)]);
        while let Some((place, node)) = waiting.pop_front() {
            for (index, child) in node.children.iter().enumerate() {
                waiting.push_back(([&*place, &[index]].concat(), child));
            }
            if is_wanted(node) {
                found.push(place);
            }
        }
        found
    }

    fn find(&self, id: &Value) -> Result<Vec<usize>, String> {
        let id = id.as_str().ok_or("The id must be a string.")?;
        let id: u64 = id.parse().map_err(|_| "Bookmark id is invalid.")?;
        let place = self.places(|node| node.id == id).pop();
        place.ok_or_else(|| "Can't find bookmark for id.".into())
    }

    fn folder(&self, id: &Value) -> Result<Vec<usize>, String> {
        let place = self
            .find(id)
            .map_err(|_| "Can't find parent bookmark for id.")?;
        if place.is_empty() {
            return Err("Can't modify the root bookmark folders.".into());
        }
        if self.node(&place).url.is_some() {
            return Err("Parameter 'parentId' does not specify a folder.".into());
        }
        Ok(place)
    }

    fn changeable(&self, id: &Value) -> Result<Vec<usize>, String> {
        let place = self.find(id)?;
        if place.len() < 2 {
            return Err("Can't modify the root bookmark folders.".into());
        }
        Ok(place)
    }

    fn describe(&self, place: &[usize], with_children: bool) -> Value {
        let node = self.node(place);
        match place.split_last() {
            Some((index, folder)) => {
                let parent = self.node(folder).id.to_string();
                node.describe(Some((&parent, *index)), with_children)
            }
            None => node.describe(None, with_children),
        }
    }

    fn describe_all(&self, places: &[Vec<usize>]) -> Value {
        places
            .iter()
            .map(|place| self.describe(place, false))
            .collect()
    }
}

impl Node {
    /// `BookmarkTreeNode`.
    fn describe(&self, parent: Option<(&str, usize)>, with_children: bool) -> Value {
        let id = self.id.to_string();
        let mut node = Map::new();
        node.insert("title".into(), json!(self.title));
        node.insert("syncing".into(), json!(false));
        node.insert("dateAdded".into(), json!(self.added as u64));
        if let Some((parent, index)) = parent {
            node.insert("parentId".into(), json!(parent));
            node.insert("index".into(), json!(index));
        }
        if let Some(url) = &self.url {
            node.insert("url".into(), json!(url));
        } else if with_children {
            let children = self.children.iter().enumerate();
            let children: Value = children
                .map(|(index, child)| child.describe(Some((&id, index)), true))
                .collect();
            node.insert("children".into(), children);
        }
        match self.id {
            BAR => node.insert("folderType".into(), json!("bookmarks-bar")),
            OTHER => node.insert("folderType".into(), json!("other")),
            _ => None,
        };
        node.insert("id".into(), json!(id));
        node.into()
    }

    fn changed(&self) -> Event {
        let mut info = json!({ "title": self.title });
        if let Some(url) = &self.url {
            info["url"] = json!(url);
        }
        ("bookmarks.onChanged", json!([self.id.to_string(), info]))
    }

    fn depth(&self) -> usize {
        1 + self.children.iter().map(Self::depth).max().unwrap_or(0)
    }

    /// Puts it and all that is in it in a list, each without its children.
    fn scatter(mut self, parent: u64, index: usize, list: &mut Vec<Old>) {
        let children = std::mem::take(&mut self.children);
        let id = self.id;
        list.push(Old {
            node: self,
            parent,
            index,
        });
        for (index, child) in children.into_iter().enumerate() {
            child.scatter(id, index, list);
        }
    }
}

struct Old {
    node: Node,
    parent: u64,
    index: usize,
}

/// An item of the browser.
struct New {
    title: String,
    url: Option<String>,
    parent: Parent,
    index: usize,
}

#[derive(Clone, Copy)]
enum Parent {
    Known(u64),
    /// By its index in the list, which is before that of the item.
    New(usize),
}

fn scatter(items: Vec<BookmarkItem>, parent: Parent, list: &mut Vec<New>) {
    for (index, item) in items.into_iter().enumerate() {
        let number = list.len();
        list.push(New {
            title: item.title,
            url: item.url,
            parent,
            index,
        });
        scatter(item.children, Parent::New(number), list);
    }
}

/// Finds which of the old items each new one is: first the same in the same folder, then one there
/// with another name or address, and at last the same in another folder. Returns their ids, 0 for
/// those that are new.
fn find_ids(new: &[New], old: &[Old]) -> Vec<u64> {
    let mut same = Left::new(old, |old| {
        (old.parent, address(&old.node.url), &*old.node.title)
    });
    let mut same_url = Left::new(old, |old| (old.parent, address(&old.node.url)));
    let mut same_title = Left::new(old, |old| {
        (old.parent, old.node.url.is_some(), &*old.node.title)
    });
    let mut elsewhere = Left::new(old, |old| (address(&old.node.url), &*old.node.title));

    let mut used = HashSet::new();
    let mut ids = vec![0; new.len()];
    let mut missing: Vec<usize> = (0..new.len()).collect();
    // Finding a folder lets those in it be found too.
    loop {
        let before = missing.len();
        for step in 0..3 {
            missing.retain(|number| {
                let item = &new[*number];
                let parent = match item.parent {
                    Parent::Known(id) => id,
                    Parent::New(number) => ids[number],
                };
                let url = address(&item.url);
                let id = match step {
                    0 => same.take(&(parent, url, &*item.title), &mut used),
                    // Folders have no address that could be the same.
                    1 if item.url.is_some() => same_url.take(&(parent, url), &mut used),
                    1 => None,
                    _ => {
                        let key = (parent, item.url.is_some(), &*item.title);
                        same_title.take(&key, &mut used)
                    }
                };
                ids[*number] = id.unwrap_or(0);
                id.is_none()
            });
        }
        if missing.len() < before {
            continue;
        }
        missing.retain(|number| {
            let item = &new[*number];
            let id = elsewhere.take(&(address(&item.url), &*item.title), &mut used);
            ids[*number] = id.unwrap_or(0);
            id.is_none()
        });
        if missing.len() == before {
            return ids;
        }
    }
}

/// Folders have one that no bookmark has.
fn address(url: &Option<String>) -> &str {
    url.as_deref().unwrap_or("folder:")
}

/// The ids of what no item has been found for, in their order.
struct Left<K>(HashMap<K, VecDeque<u64>>);

impl<K: Eq + Hash> Left<K> {
    fn new<'a>(old: &'a [Old], key: impl Fn(&'a Old) -> K) -> Self {
        let mut left: HashMap<K, VecDeque<u64>> = HashMap::new();
        for old in old {
            left.entry(key(old)).or_default().push_back(old.node.id);
        }
        Self(left)
    }

    fn take(&mut self, key: &K, used: &mut HashSet<u64>) -> Option<u64> {
        let ids = self.0.get_mut(key)?;
        while let Some(id) = ids.pop_front() {
            if used.insert(id) {
                return Some(id);
            }
        }
        None
    }
}

fn moved(id: u64, parent: u64, index: usize, old: &Old) -> Event {
    let info = json!({
        "parentId": parent.to_string(),
        "index": index,
        "oldParentId": old.parent.to_string(),
        "oldIndex": old.index,
    });
    ("bookmarks.onMoved", json!([id.to_string(), info]))
}

/// The places of as many numbers as possible that rise from one to the next.
fn longest_rising(numbers: &[usize]) -> HashSet<usize> {
    // For each length, where the row ends that has the smallest last number.
    let mut ends: Vec<usize> = Vec::new();
    let mut before: Vec<Option<usize>> = Vec::with_capacity(numbers.len());
    for (place, number) in numbers.iter().enumerate() {
        let length = ends.partition_point(|end| numbers[*end] < *number);
        before.push(length.checked_sub(1).map(|shorter| ends[shorter]));
        match ends.get_mut(length) {
            Some(end) => *end = place,
            None => ends.push(place),
        }
    }
    let mut row = HashSet::new();
    let mut place = ends.last().copied();
    while let Some(now) = place {
        row.insert(now);
        place = before[now];
    }
    row
}

/// The index that a call gives, or the end.
fn index(value: &Value, count: usize) -> Result<usize, String> {
    match value {
        Value::Null => Ok(count),
        value => value
            .as_u64()
            .and_then(|index| usize::try_from(index).ok())
            .filter(|index| *index <= count)
            .ok_or_else(|| "Index out of bounds.".into()),
    }
}

fn valid_url(url: &str) -> Result<String, String> {
    match url::Url::parse(url) {
        Ok(url) => Ok(url.into()),
        Err(_) => Err("Invalid URL.".into()),
    }
}

/// What `chrome.bookmarks.search` looks for.
struct Query {
    /// In lower case. Each has to be in the title or the address.
    words: Vec<String>,
    title: Option<String>,
    url: Option<String>,
}

impl Query {
    fn new(query: &Value) -> Result<Self, String> {
        let text = |key: &str| query[key].as_str().map(str::to_owned);
        let words = match query {
            Value::String(words) => Some(words.clone()),
            Value::Object(_) => text("query"),
            _ => return Err("The query must be a string or an object.".into()),
        };
        let words = words.unwrap_or_default().to_lowercase();
        Ok(Self {
            words: words.split_whitespace().map(str::to_owned).collect(),
            title: text("title"),
            url: text("url").map(|url| valid_url(&url)).transpose()?,
        })
    }

    fn matches(&self, node: &Node) -> bool {
        let is_empty = self.words.is_empty() && self.title.is_none() && self.url.is_none();
        let title = node.title.to_lowercase();
        let url = node.url.as_deref().unwrap_or_default().to_lowercase();
        !is_empty
            && self
                .words
                .iter()
                .all(|word| title.contains(word) || url.contains(word))
            && self.title.as_ref().is_none_or(|title| node.title == *title)
            && self
                .url
                .as_ref()
                .is_none_or(|url| node.url.as_ref() == Some(url))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(title: &str) -> BookmarkItem {
        BookmarkItem {
            title: title.into(),
            url: Some(format!("https://{title}.example/")),
            children: Vec::new(),
        }
    }

    fn folder(title: &str, children: Vec<BookmarkItem>) -> BookmarkItem {
        BookmarkItem {
            title: title.into(),
            url: None,
            children,
        }
    }

    fn open(name: &str) -> Bookmarks {
        let folder = std::env::temp_dir().join("sanderling-bookmark-ids");
        let path = folder.join(format!("{name}-{}.json", std::process::id()));
        _ = std::fs::remove_file(&path);
        Bookmarks::open(&path)
    }

    fn id(bookmarks: &mut Bookmarks, title: &str) -> Value {
        let (found, _) = bookmarks
            .call("search", &[json!({ "title": title })])
            .unwrap();
        found[0]["id"].clone()
    }

    fn names(events: &[Event]) -> Vec<String> {
        let name = |(name, args): &Event| {
            let name = name.trim_start_matches("bookmarks.on");
            format!("{name} {}", args[0].as_str().unwrap())
        };
        events.iter().map(name).collect()
    }

    #[test]
    fn follows_the_browser() {
        let mut bookmarks = open("follows");
        let inside = || vec![page("c"), page("d")];
        let bar = vec![page("a"), page("b"), folder("f", inside())];
        assert_eq!(names(&bookmarks.update(bar.clone(), Vec::new())), [""; 0]);
        let mut id = |title: &str| id(&mut bookmarks, title).as_str().unwrap().to_owned();
        let (a, b, c, f) = (id("a"), id("b"), id("c"), id("f"));
        assert_eq!(names(&bookmarks.update(bar, Vec::new())), [""; 0]);

        // The first moves to the end, which is one move.
        let bar = vec![page("b"), folder("f", inside()), page("a")];
        let events = bookmarks.update(bar, Vec::new());
        assert_eq!(names(&events), [format!("Moved {a}")]);
        assert_eq!(events[0].1[1]["index"], 2);
        assert_eq!(events[0].1[1]["oldIndex"], 0);

        // Another name, a whole folder in another place, and one less.
        let mut renamed = page("b");
        renamed.title = "B".into();
        let bar = vec![renamed];
        let events = bookmarks.update(bar, vec![folder("f", inside())]);
        let expected = [
            format!("Changed {b}"),
            format!("Moved {f}"),
            format!("Removed {a}"),
        ];
        assert_eq!(names(&events), expected);
        let (children, _) = bookmarks.call("getChildren", &[json!(f)]).unwrap();
        assert_eq!(children[0]["id"], c);
        assert_eq!(children[0]["parentId"], f);

        // The ids are still the same when the browser runs again.
        let path = bookmarks.path.clone();
        let mut bookmarks = Bookmarks::open(&path);
        bookmarks.update(Vec::new(), vec![folder("f", inside())]);
        assert_eq!(super::tests::id(&mut bookmarks, "c"), c);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn does_what_extensions_ask() {
        let mut bookmarks = open("calls");
        assert!(bookmarks.call("getTree", &[]).is_err());
        bookmarks.update(vec![page("a"), page("b"), page("c")], Vec::new());
        let (made, events) = bookmarks
            .call(
                "create",
                &[json!({ "title": "folder", "parentId": "1", "index": 0 })],
            )
            .unwrap();
        assert_eq!(
            names(&events),
            [format!("Created {}", made["id"].as_str().unwrap())]
        );
        let c = id(&mut bookmarks, "c");
        let into = json!({ "parentId": made["id"] });
        let (moved, _) = bookmarks.call("move", &[c.clone(), into.clone()]).unwrap();
        assert_eq!(
            (&moved["parentId"], &moved["index"]),
            (&made["id"], &json!(0))
        );
        let itself = [made["id"].clone(), into];
        assert!(bookmarks.call("move", &itself).is_err());
        let a = id(&mut bookmarks, "a");
        let (moved, _) = bookmarks
            .call("move", &[a.clone(), json!({ "index": 3 })])
            .unwrap();
        assert_eq!(moved["index"], 2);
        let title = json!({ "title": "A" });
        bookmarks.call("update", &[a.clone(), title]).unwrap();
        assert!(bookmarks.call("remove", &[made["id"].clone()]).is_err());
        assert!(bookmarks.call("removeTree", &[json!("1")]).is_err());
        bookmarks.call("removeTree", &[made["id"].clone()]).unwrap();
        let (tree, _) = bookmarks.call("getTree", &[]).unwrap();
        let bar = &tree[0]["children"][0];
        assert_eq!(bar["id"], "1");
        let titles: Vec<_> = bar["children"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| &n["title"])
            .collect();
        assert_eq!(titles, ["b", "A"]);

        let changes = bookmarks.take_changes();
        assert_eq!(changes.len(), 5);
        assert_eq!(
            changes[1],
            BookmarkChange::Move {
                from: vec![0, 3],
                to: vec![0, 0, 0]
            }
        );
        assert_eq!(
            changes[2],
            BookmarkChange::Move {
                from: vec![0, 1],
                to: vec![0, 2]
            }
        );
        assert_eq!(changes[4], BookmarkChange::Remove { place: vec![0, 0] });
        let (found, _) = bookmarks.call("search", &[json!("EXAMPLE b")]).unwrap();
        assert_eq!(found.as_array().unwrap().len(), 1);
        assert!(bookmarks.call("get", &[json!("99")]).is_err());
        std::fs::remove_file(&bookmarks.path).unwrap();
    }

    #[test]
    fn rising_numbers() {
        let rising = |numbers: &[usize]| {
            let mut places: Vec<_> = longest_rising(numbers).into_iter().collect();
            places.sort_unstable();
            places
        };
        assert_eq!(rising(&[1, 2, 0]), [0, 1]);
        assert_eq!(rising(&[3, 0, 1, 2]), [1, 2, 3]);
        assert_eq!(rising(&[]), [0; 0]);
    }
}
