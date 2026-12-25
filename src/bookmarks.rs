//! The user's bookmarks, and the file that keeps them.

use std::error::Error;
use std::fs::File;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

const VERSION: u32 = 1;
/// How many folders can be inside each other. The file cannot be read back with many more.
const DEEPEST: usize = 40;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Item {
    Folder {
        title: String,
        items: Vec<Item>,
    },
    Page {
        title: String,
        url: String,
        /// A PNG in base64.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon: Option<String>,
    },
}

impl Item {
    pub fn title(&self) -> &str {
        match self {
            Self::Folder { title, .. } | Self::Page { title, .. } => title,
        }
    }

    /// How many folders are inside each other, this one included.
    fn depth(&self) -> usize {
        match self {
            Self::Page { .. } => 0,
            Self::Folder { items, .. } => 1 + items.iter().map(Self::depth).max().unwrap_or(0),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Root {
    /// What the bookmarks bar shows.
    Bar,
    Other,
}

/// Where a bookmark or a folder is: the way to it, as the index in each folder. Without any steps
/// it is the root itself. Every change to the bookmarks can make it point elsewhere.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub root: Root,
    pub steps: Vec<usize>,
}

impl Place {
    pub fn root(root: Root) -> Self {
        Self {
            root,
            steps: Vec::new(),
        }
    }

    pub fn child(&self, index: usize) -> Self {
        let mut steps = self.steps.clone();
        steps.push(index);
        Self {
            root: self.root,
            steps,
        }
    }

    /// The folder that this is in, and its index there. None for a root.
    pub fn parent(&self) -> Option<(Self, usize)> {
        let (index, steps) = self.steps.split_last()?;
        let folder = Self {
            root: self.root,
            steps: steps.to_vec(),
        };
        Some((folder, *index))
    }

    /// Whether this is `other` or somewhere inside it.
    pub fn is_in(&self, other: &Self) -> bool {
        self.root == other.root && self.steps.starts_with(&other.steps)
    }
}

#[derive(Default, Deserialize)]
struct Saved {
    version: u32,
    #[serde(default = "yes")]
    show_bar: bool,
    #[serde(default)]
    bar: Vec<Item>,
    #[serde(default)]
    other: Vec<Item>,
}

#[derive(Serialize)]
struct Saving<'a> {
    version: u32,
    show_bar: bool,
    bar: &'a [Item],
    other: &'a [Item],
}

fn yes() -> bool {
    true
}

pub struct Bookmarks {
    path: PathBuf,
    /// When the file was last written, as far as this browser knows.
    written: Option<SystemTime>,
    show_bar: bool,
    bar: Vec<Item>,
    other: Vec<Item>,
    /// What was deleted last.
    deleted: Option<(Place, Item)>,
}

impl Bookmarks {
    /// Reads the file. One that cannot be understood is put aside, not overwritten.
    pub fn open(path: PathBuf) -> Self {
        let mut bookmarks = Self {
            path,
            written: None,
            show_bar: true,
            bar: Vec::new(),
            other: Vec::new(),
            deleted: None,
        };
        if let Err(error) = bookmarks.read() {
            let aside = bookmarks.path.with_extension("damaged.json");
            eprintln!(
                "sanderling: could not read the bookmarks, so they are now in {}: {error}",
                aside.display()
            );
            if let Err(error) = std::fs::rename(&bookmarks.path, &aside) {
                eprintln!("sanderling: could not move the bookmarks: {error}");
            }
        }
        bookmarks
    }

    fn read(&mut self) -> Result<(), Box<dyn Error>> {
        let written = modified(&self.path);
        let text = match std::fs::read(&self.path) {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        let saved: Saved = serde_json::from_slice(&text)?;
        if saved.version != VERSION {
            return Err(format!("version {} is not known here", saved.version).into());
        }
        self.show_bar = saved.show_bar;
        self.bar = saved.bar;
        self.other = saved.other;
        self.deleted = None;
        self.written = written;
        Ok(())
    }

    /// Reads the file again if another window of the browser has changed it. Returns whether it
    /// has.
    pub fn refresh(&mut self) -> bool {
        let written = modified(&self.path);
        written.is_some() && written != self.written && self.read().is_ok()
    }

    /// Writes a new file and then puts it in the place of the old one, so that there always is a
    /// whole one.
    fn save(&mut self) {
        let saving = Saving {
            version: VERSION,
            show_bar: self.show_bar,
            bar: &self.bar,
            other: &self.other,
        };
        let new = self.path.with_extension("new.json");
        let result = serde_json::to_vec(&saving)
            .map_err(std::io::Error::from)
            .and_then(|text| {
                if let Some(folder) = self.path.parent() {
                    std::fs::create_dir_all(folder)?;
                }
                let mut file = File::create(&new)?;
                file.write_all(&text)?;
                file.sync_all()?;
                drop(file);
                std::fs::rename(&new, &self.path)
            });
        match result {
            Ok(()) => self.written = modified(&self.path),
            Err(error) => eprintln!("sanderling: could not save the bookmarks: {error}"),
        }
    }

    // Looking

    pub fn shows_bar(&self) -> bool {
        self.show_bar
    }

    /// What is in a folder.
    pub fn items(&self, folder: &Place) -> Option<&[Item]> {
        let mut items = match folder.root {
            Root::Bar => &self.bar,
            Root::Other => &self.other,
        };
        for step in &folder.steps {
            match items.get(*step)? {
                Item::Folder { items: inside, .. } => items = inside,
                Item::Page { .. } => return None,
            }
        }
        Some(items)
    }

    fn items_mut(&mut self, folder: &Place) -> Option<&mut Vec<Item>> {
        let mut items = match folder.root {
            Root::Bar => &mut self.bar,
            Root::Other => &mut self.other,
        };
        for step in &folder.steps {
            match items.get_mut(*step)? {
                Item::Folder { items: inside, .. } => items = inside,
                Item::Page { .. } => return None,
            }
        }
        Some(items)
    }

    pub fn get(&self, place: &Place) -> Option<&Item> {
        let (folder, index) = place.parent()?;
        self.items(&folder)?.get(index)
    }

    /// The first bookmark of a page.
    pub fn find(&self, url: &str) -> Option<Place> {
        fn look(items: &[Item], url: &str, steps: &mut Vec<usize>) -> bool {
            for (index, item) in items.iter().enumerate() {
                steps.push(index);
                let is_here = match item {
                    Item::Page { url: here, .. } => here == url,
                    Item::Folder { items, .. } => look(items, url, steps),
                };
                if is_here {
                    return true;
                }
                steps.pop();
            }
            false
        }
        [(Root::Bar, &self.bar), (Root::Other, &self.other)]
            .into_iter()
            .find_map(|(root, items)| {
                let mut steps = Vec::new();
                look(items, url, &mut steps).then_some(Place { root, steps })
            })
    }

    /// The address and name of every page, with the names of the folders it is in.
    pub fn pages(&self) -> Vec<(String, String, String)> {
        fn collect(items: &[Item], folders: &str, pages: &mut Vec<(String, String, String)>) {
            for item in items {
                match item {
                    Item::Page { title, url, .. } => {
                        pages.push((url.clone(), title.clone(), folders.to_owned()));
                    }
                    Item::Folder { title, items } => {
                        collect(items, format!("{folders} {title}").trim(), pages);
                    }
                }
            }
        }
        let mut pages = Vec::new();
        collect(&self.bar, "", &mut pages);
        collect(&self.other, "", &mut pages);
        pages
    }

    /// All folders in the order that a list shows them, the roots included.
    pub fn folders(&self) -> Vec<Place> {
        fn collect(items: &[Item], folder: &Place, folders: &mut Vec<Place>) {
            folders.push(folder.clone());
            for (index, item) in items.iter().enumerate() {
                if let Item::Folder { items, .. } = item {
                    collect(items, &folder.child(index), folders);
                }
            }
        }
        let mut folders = Vec::new();
        collect(&self.bar, &Place::root(Root::Bar), &mut folders);
        collect(&self.other, &Place::root(Root::Other), &mut folders);
        folders
    }

    /// What a folder is called.
    pub fn folder_name(&self, folder: &Place) -> &str {
        match (self.get(folder), folder.root) {
            (Some(item), _) => item.title(),
            (None, Root::Bar) => "Bookmarks bar",
            (None, Root::Other) => "Other bookmarks",
        }
    }

    // Changing

    pub fn show_bar(&mut self, show: bool) {
        self.show_bar = show;
        self.save();
    }

    /// Puts something in a folder, at the end if the index is larger. Returns where it is now, or
    /// None if that is not possible.
    pub fn insert(&mut self, folder: &Place, index: usize, item: Item) -> Option<Place> {
        let place = self.put(folder, index, item)?;
        self.deleted = None;
        self.save();
        Some(place)
    }

    fn put(&mut self, folder: &Place, index: usize, item: Item) -> Option<Place> {
        if folder.steps.len() + item.depth() > DEEPEST {
            return None;
        }
        let items = self.items_mut(folder)?;
        let index = index.min(items.len());
        items.insert(index, item);
        Some(folder.child(index))
    }

    fn take(&mut self, place: &Place) -> Option<Item> {
        let (folder, index) = place.parent()?;
        let items = self.items_mut(&folder)?;
        (index < items.len()).then(|| items.remove(index))
    }

    pub fn delete(&mut self, place: &Place) {
        if let Some(item) = self.take(place) {
            self.deleted = Some((place.clone(), item));
            self.save();
        }
    }

    pub fn can_undo(&self) -> bool {
        self.deleted.is_some()
    }

    /// Brings back what was deleted last.
    pub fn undo(&mut self) {
        if let Some((place, item)) = self.deleted.take()
            && let Some((folder, index)) = place.parent()
        {
            self.put(&folder, index, item);
            self.save();
        }
    }

    /// Gives a bookmark or a folder another name, and a bookmark another address.
    pub fn edit(&mut self, place: &Place, new_title: &str, new_url: Option<&str>) {
        let is_same = match self.get(place) {
            Some(Item::Folder { title, .. }) => title == new_title,
            Some(Item::Page { title, url, .. }) => {
                title == new_title && new_url.is_none_or(|new_url| new_url == url)
            }
            None => true,
        };
        let Some((folder, index)) = place.parent().filter(|_| !is_same) else {
            return;
        };
        let items = self.items_mut(&folder);
        match items.and_then(|items| items.get_mut(index)) {
            Some(Item::Folder { title, .. }) => *title = new_title.to_owned(),
            Some(Item::Page { title, url, icon }) => {
                *title = new_title.to_owned();
                if let Some(new_url) = new_url
                    && new_url != url
                {
                    *url = new_url.to_owned();
                    *icon = None;
                }
            }
            None => return,
        }
        self.deleted = None;
        self.save();
    }

    /// Moves something to a folder, in front of what is at `index` there now.
    pub fn relocate(&mut self, from: &Place, folder: &Place, index: usize) {
        let Some((old_folder, old_index)) = from.parent() else {
            return;
        };
        let is_same_place = old_folder == *folder && (index == old_index || index == old_index + 1);
        if is_same_place || folder.is_in(from) || self.items(folder).is_none() {
            return;
        }
        let Some(item) = self.take(from) else { return };
        // Everything after it in its old folder has moved up by one.
        let mut folder = folder.clone();
        let mut index = index;
        if folder == old_folder {
            index -= usize::from(index > old_index);
        } else if folder.is_in(&old_folder) {
            let step = &mut folder.steps[old_folder.steps.len()];
            *step -= usize::from(*step > old_index);
        }
        if self.put(&folder, index, item.clone()).is_none() {
            self.put(&old_folder, old_index, item);
            return;
        }
        self.deleted = None;
        self.save();
    }

    /// Takes something from one place and puts it in another, as that is without it.
    pub fn put_elsewhere(&mut self, from: &Place, to: &Place) {
        let Some((folder, index)) = to.parent() else {
            return;
        };
        let Some(item) = self.take(from) else { return };
        if self.put(&folder, index, item.clone()).is_none()
            && let Some((folder, index)) = from.parent()
        {
            self.put(&folder, index, item);
        }
        self.deleted = None;
        self.save();
    }

    /// Keeps the icon of a page for all its bookmarks that have none. Returns whether there were
    /// any.
    pub fn set_icon(&mut self, page: &str, new_icon: impl FnOnce() -> Option<String>) -> bool {
        fn missing<'a>(items: &'a mut [Item], page: &str, icons: &mut Vec<&'a mut Option<String>>) {
            for item in items {
                match item {
                    Item::Page { url, icon, .. } if url == page && icon.is_none() => {
                        icons.push(icon);
                    }
                    Item::Page { .. } => {}
                    Item::Folder { items, .. } => missing(items, page, icons),
                }
            }
        }
        let mut icons = Vec::new();
        missing(&mut self.bar, page, &mut icons);
        missing(&mut self.other, page, &mut icons);
        if icons.is_empty() {
            return false;
        }
        let Some(new_icon) = new_icon() else {
            return false;
        };
        for icon in icons {
            *icon = Some(new_icon.clone());
        }
        self.save();
        true
    }

    /// Adds bookmarks from another browser, without those that are in the same folder already.
    /// Returns how many pages are new.
    pub fn import(&mut self, bar: Vec<Item>, other: Vec<Item>) -> usize {
        let added = merge(&mut self.bar, bar, 0) + merge(&mut self.other, other, 0);
        self.deleted = None;
        self.save();
        added
    }
}

fn merge(items: &mut Vec<Item>, new: Vec<Item>, depth: usize) -> usize {
    let mut added = 0;
    for item in new {
        match item {
            Item::Page { title, url, icon } => {
                let known = items.iter_mut().find_map(|item| match item {
                    Item::Page {
                        url: here, icon, ..
                    } if *here == url => Some(icon),
                    _ => None,
                });
                match known {
                    Some(known) => {
                        if known.is_none() {
                            *known = icon;
                        }
                    }
                    None => {
                        items.push(Item::Page { title, url, icon });
                        added += 1;
                    }
                }
            }
            Item::Folder { items: inside, .. } if depth == DEEPEST => {
                added += merge(items, inside, depth);
            }
            Item::Folder {
                title,
                items: inside,
            } => {
                let known = items.iter().position(
                    |item| matches!(item, Item::Folder { title: here, .. } if *here == title),
                );
                let index = known.unwrap_or_else(|| {
                    items.push(Item::Folder {
                        title,
                        items: Vec::new(),
                    });
                    items.len() - 1
                });
                if let Item::Folder { items, .. } = &mut items[index] {
                    added += merge(items, inside, depth + 1);
                }
            }
        }
    }
    added
}

fn modified(path: &Path) -> Option<SystemTime> {
    path.metadata().ok()?.modified().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(name: &str) -> Item {
        Item::Page {
            title: name.into(),
            url: format!("https://{name}.example/"),
            icon: None,
        }
    }

    fn folder(name: &str, items: Vec<Item>) -> Item {
        Item::Folder {
            title: name.into(),
            items,
        }
    }

    fn place(steps: &[usize]) -> Place {
        Place {
            root: Root::Bar,
            steps: steps.to_vec(),
        }
    }

    /// Bookmarks in a new folder with a name of its own.
    fn empty(name: &str) -> Bookmarks {
        let folder = std::env::temp_dir().join(format!("sanderling-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        Bookmarks::open(folder.join("bookmarks.json"))
    }

    /// `a [b c] d`
    fn filled(name: &str) -> Bookmarks {
        let mut bookmarks = empty(name);
        let items = vec![
            page("a"),
            folder("f", vec![page("b"), page("c")]),
            page("d"),
        ];
        assert_eq!(bookmarks.import(items, Vec::new()), 4);
        bookmarks
    }

    fn show(items: &[Item]) -> String {
        let names: Vec<_> = items
            .iter()
            .map(|item| match item {
                Item::Page { title, .. } => title.clone(),
                Item::Folder { items, .. } => format!("[{}]", show(items)),
            })
            .collect();
        names.join(" ")
    }

    #[test]
    fn survives_a_restart() {
        let mut bookmarks = filled("restart");
        bookmarks.show_bar(false);
        assert!(bookmarks.set_icon("https://b.example/", || Some("AAAA".into())));
        let mut again = Bookmarks::open(bookmarks.path.clone());
        assert_eq!(again.bar, bookmarks.bar);
        assert!(!again.shows_bar());
        assert_eq!(again.find("https://c.example/"), Some(place(&[1, 1])));
        assert_eq!(again.find("https://x.example/"), None);

        assert!(!again.refresh());
        std::thread::sleep(std::time::Duration::from_millis(20));
        bookmarks.delete(&place(&[0]));
        assert!(again.refresh());
        assert_eq!(show(&again.bar), "[b c] d");
    }

    #[test]
    fn damaged_files_are_kept() {
        for text in ["{\"version\":1,\"bar\":[", "{\"version\":2}"] {
            let mut bookmarks = empty("damaged");
            std::fs::create_dir_all(bookmarks.path.parent().unwrap()).unwrap();
            std::fs::write(&bookmarks.path, text).unwrap();
            bookmarks = Bookmarks::open(bookmarks.path.clone());
            bookmarks.insert(&place(&[]), 0, page("a"));
            let aside = bookmarks.path.with_extension("damaged.json");
            assert_eq!(std::fs::read_to_string(aside).unwrap(), text);
            assert_eq!(show(&Bookmarks::open(bookmarks.path.clone()).bar), "a");
        }
    }

    #[test]
    fn moving() {
        for (from, to, index, after) in [
            (&[0][..], &[][..], 3, "[b c] d a"),
            (&[0], &[], 2, "[b c] a d"),
            (&[2], &[], 0, "d a [b c]"),
            (&[0], &[], 1, "a [b c] d"),
            (&[0], &[1], 9, "[b c a] d"),
            (&[1, 0], &[], 0, "b a [c] d"),
            // Not into itself.
            (&[1], &[1], 0, "a [b c] d"),
        ] {
            let mut bookmarks = filled("moving");
            bookmarks.relocate(&place(from), &place(to), index);
            assert_eq!(show(&bookmarks.bar), after, "{from:?} to {to:?} {index}");
        }
    }

    #[test]
    fn deleting_can_be_undone() {
        let mut bookmarks = filled("deleting");
        bookmarks.delete(&place(&[1]));
        assert_eq!(show(&bookmarks.bar), "a d");
        assert!(bookmarks.can_undo());
        bookmarks.undo();
        assert_eq!(show(&bookmarks.bar), "a [b c] d");
        assert!(!bookmarks.can_undo());
    }

    #[test]
    fn importing_twice_adds_nothing() {
        let mut bookmarks = filled("importing");
        let items = || {
            vec![
                folder("f", vec![page("c"), page("e")]),
                page("a"),
                folder("g", vec![page("a")]),
            ]
        };
        assert_eq!(bookmarks.import(items(), Vec::new()), 2);
        assert_eq!(show(&bookmarks.bar), "a [b c e] d [a]");
        assert_eq!(bookmarks.import(items(), Vec::new()), 0);
        assert_eq!(bookmarks.folders().len(), 4);
    }

    #[test]
    fn very_deep_folders_can_be_read_back() {
        let mut bookmarks = empty("deep");
        let deep = (0..200).fold(page("a"), |item, _| folder("f", vec![item]));
        assert_eq!(bookmarks.insert(&place(&[]), 0, deep.clone()), None);
        assert_eq!(bookmarks.import(vec![deep], Vec::new()), 1);
        assert_eq!(Bookmarks::open(bookmarks.path.clone()).bar, bookmarks.bar);
    }
}
