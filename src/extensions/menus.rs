//! `chrome.contextMenus`: what extensions add to the menu of a right click.

use std::error::Error;
use std::path::Path;

use serde_json::{Map, Value, json};
use servo::{ContextMenuElementInformation, ContextMenuElementInformationFlags as Flags};
use url::Url;

use super::manifest::{Extension, parse_patterns};
use super::rulesets::{load, save};
use super::session::frame_id;
use super::storage::{Limits, StorageArea};

const CONTEXTS: &[&str] = &[
    "all",
    "page",
    "frame",
    "selection",
    "link",
    "editable",
    "image",
    "video",
    "audio",
    "launcher",
    "browser_action",
    "page_action",
    "action",
    "tab",
];
const MOST_FOR_BUTTON: usize = 6;
/// Selected text in a title is cut to this length.
const LONGEST_SELECTION: usize = 50;

/// A row of the menu. Those of a group follow it, with a greater depth.
#[derive(Clone, Debug, PartialEq)]
pub struct MenuEntry {
    pub extension_id: String,
    pub label: String,
    pub depth: usize,
    pub kind: MenuKind,
    pub is_enabled: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum MenuKind {
    /// With the extension's name for it, and whether it has a check mark.
    Item {
        id: Value,
        is_checked: bool,
    },
    Group,
    Separator,
}

/// The items of one extension, in the order it made them.
pub struct Menus {
    /// As the extension wrote them, all with an id.
    items: Vec<Map<String, Value>>,
    /// Keeps the items of extensions whose background page is not always open. Such an extension
    /// makes them only once.
    saved: Option<StorageArea>,
}

impl Menus {
    pub fn new(extension: &Extension, folder: &Path) -> Result<Self, Box<dyn Error>> {
        let background = extension.background.as_ref();
        if background.is_none_or(|background| background.persistent) {
            return Ok(Self {
                items: Vec::new(),
                saved: None,
            });
        }
        let mut saved = StorageArea::open(folder.join("menus.json"), Limits::default())
            .map_err(|error| format!("the extension's menus cannot be read: {error}"))?;
        let stored = saved.items()?;
        // A new version makes them again.
        let items = if load::<String>(&stored, "version") == extension.version {
            load(&stored, "items")
        } else {
            save(&mut saved, "version", &extension.version);
            save(&mut saved, "items", &json!([]));
            Vec::new()
        };
        Ok(Self {
            items,
            saved: Some(saved),
        })
    }

    /// Carries out `chrome.contextMenus.{name}(...args)`.
    pub fn call(&mut self, name: &str, args: &[Value]) -> Result<Option<Value>, String> {
        let first = args.first().unwrap_or(&Value::Null);
        match name {
            "create" => {
                let item = first.as_object().ok_or("The details must be an object.")?;
                if self.find(&item["id"]).is_ok() {
                    return Err(format!(
                        "Cannot create item with duplicate id {}",
                        show(&item["id"])
                    ));
                }
                self.check(item)?;
                self.items.push(item.clone());
                if is_true(item, "checked") {
                    self.uncheck_others(self.items.len() - 1);
                }
            }
            "update" => {
                let index = self.find(first)?;
                let mut item = self.items[index].clone();
                let changes = args.get(1).and_then(Value::as_object);
                for (key, value) in changes.into_iter().flatten() {
                    if key != "id" && !value.is_null() {
                        item.insert(key.clone(), value.clone());
                    }
                }
                self.check(&item)?;
                let is_checked = is_true(&item, "checked");
                self.items[index] = item;
                if is_checked {
                    self.uncheck_others(index);
                }
            }
            "remove" => {
                self.find(first)?;
                let mut removed = vec![first.clone()];
                while let Some(id) = removed.pop() {
                    self.items.retain(|item| {
                        let is_child = item.get("parentId") == Some(&id);
                        if is_child {
                            removed.push(item["id"].clone());
                        }
                        !is_child && item["id"] != id
                    });
                }
            }
            "removeAll" => self.items.clear(),
            _ => return Err(format!("There is no contextMenus.{name}.")),
        }
        self.save();
        Ok(None)
    }

    fn save(&mut self) {
        if let Some(saved) = &mut self.saved {
            save(saved, "items", &self.items);
        }
    }

    fn find(&self, id: &Value) -> Result<usize, String> {
        self.items
            .iter()
            .position(|item| item["id"] == *id)
            .ok_or_else(|| format!("Cannot find menu item with id {}", show(id)))
    }

    fn check(&self, item: &Map<String, Value>) -> Result<(), String> {
        if text(item, "title").is_empty() && text(item, "type") != "separator" {
            return Err("All menu items except for separators must have a title".into());
        }
        if !matches!(
            text(item, "type"),
            "" | "normal" | "checkbox" | "radio" | "separator"
        ) {
            return Err(format!("Not a type of menu item: {}", text(item, "type")));
        }
        if let Some(context) = contexts(item).find(|context| !CONTEXTS.contains(context)) {
            return Err(format!("Not a context: {context}"));
        }
        for key in ["documentUrlPatterns", "targetUrlPatterns"] {
            parse_patterns(&strings(item, key)).map_err(|error| error.to_string())?;
        }
        // None of those above it can be the item itself.
        let mut parent = item.get("parentId").filter(|parent| !parent.is_null());
        while let Some(id) = parent {
            if *id == item["id"] {
                return Err("Cannot set a menu item as its own parent".into());
            }
            parent = self.items[self.find(id)?]
                .get("parentId")
                .filter(|parent| !parent.is_null());
        }
        Ok(())
    }

    /// Of the radio buttons next to each other, one is on.
    fn uncheck_others(&mut self, chosen: usize) {
        if text(&self.items[chosen], "type") != "radio" {
            return;
        }
        let parent = self.items[chosen].get("parentId").cloned();
        let siblings: Vec<usize> = (0..self.items.len())
            .filter(|index| self.items[*index].get("parentId") == parent.as_ref())
            .collect();
        let is_radio = |index: &&usize| text(&self.items[**index], "type") == "radio";
        let (before, after): (Vec<usize>, Vec<usize>) =
            siblings.iter().partition(|index| **index < chosen);
        let group: Vec<usize> = before
            .iter()
            .rev()
            .take_while(is_radio)
            .chain(after.iter().skip(1).take_while(is_radio))
            .copied()
            .collect();
        for index in group {
            self.items[index].insert("checked".into(), json!(false));
        }
    }

    /// The rows for a place on a page.
    pub fn entries(
        &self,
        extension: &Extension,
        info: &ContextMenuElementInformation,
    ) -> Vec<MenuEntry> {
        let mut entries = Vec::new();
        let is_wanted = |item: &Map<String, Value>| is_wanted(item, info);
        self.add_children(None, 0, &extension.id, info, &is_wanted, &mut entries);
        // Several share one row, as in Chrome.
        if entries.iter().filter(|entry| entry.depth == 0).count() > 1 {
            for entry in &mut entries {
                entry.depth += 1;
            }
            let group = MenuEntry {
                extension_id: extension.id.clone(),
                label: extension.name.clone(),
                depth: 0,
                kind: MenuKind::Group,
                is_enabled: true,
            };
            entries.insert(0, group);
        }
        entries
    }

    /// The rows for the extension's own button.
    pub fn button_entries(&self, extension: &Extension) -> Vec<MenuEntry> {
        let is_wanted = |item: &Map<String, Value>| {
            contexts(item).any(|context| {
                matches!(context, "all" | "action" | "browser_action" | "page_action")
            })
        };
        let info = ContextMenuElementInformation::default();
        let mut entries = Vec::new();
        self.add_children(None, 0, &extension.id, &info, &is_wanted, &mut entries);
        // As many as in Chrome.
        let mut count = 0;
        entries.retain(|entry| {
            count += usize::from(entry.depth == 0);
            count <= MOST_FOR_BUTTON
        });
        entries
    }

    fn add_children(
        &self,
        parent: Option<&Value>,
        depth: usize,
        extension_id: &str,
        info: &ContextMenuElementInformation,
        is_wanted: &dyn Fn(&Map<String, Value>) -> bool,
        entries: &mut Vec<MenuEntry>,
    ) {
        let first = entries.len();
        for item in &self.items {
            let parent_of_item = item.get("parentId").filter(|parent| !parent.is_null());
            if parent_of_item != parent
                || item.get("visible") == Some(&Value::Bool(false))
                || !is_wanted(item)
            {
                continue;
            }
            let index = entries.len();
            let is_separator = text(item, "type") == "separator";
            // One at the start or after another would separate nothing.
            if is_separator
                && entries[first..]
                    .iter()
                    .rfind(|entry| entry.depth == depth)
                    .is_none_or(|entry| entry.kind == MenuKind::Separator)
            {
                continue;
            }
            entries.push(MenuEntry {
                extension_id: extension_id.to_owned(),
                label: label(text(item, "title"), info),
                depth,
                kind: if is_separator {
                    MenuKind::Separator
                } else {
                    MenuKind::Item {
                        id: item["id"].clone(),
                        is_checked: is_true(item, "checked"),
                    }
                },
                is_enabled: item.get("enabled") != Some(&Value::Bool(false)),
            });
            self.add_children(
                Some(&item["id"]),
                depth + 1,
                extension_id,
                info,
                is_wanted,
                entries,
            );
            if entries.len() > index + 1 {
                entries[index].kind = MenuKind::Group;
            }
        }
        if entries.len() > first
            && entries
                .last()
                .is_some_and(|entry| entry.kind == MenuKind::Separator)
        {
            entries.pop();
        }
    }

    /// Returns `OnClickData`.
    pub fn click(&mut self, id: &Value, info: &ContextMenuElementInformation) -> Option<Value> {
        let index = self.find(id).ok()?;
        let mut data = describe(info);
        data["menuItemId"] = id.clone();
        if let Some(parent) = self.items[index].get("parentId") {
            data["parentMenuItemId"] = parent.clone();
        }
        let kind = text(&self.items[index], "type").to_owned();
        if matches!(kind.as_str(), "checkbox" | "radio") {
            let was_checked = is_true(&self.items[index], "checked");
            let is_checked = kind == "radio" || !was_checked;
            data["wasChecked"] = json!(was_checked);
            data["checked"] = json!(is_checked);
            self.items[index].insert("checked".into(), json!(is_checked));
            self.uncheck_others(index);
            self.save();
        }
        Some(data)
    }
}

/// The source and the kind of a picture, video or sound.
fn media(info: &ContextMenuElementInformation) -> Option<(&'static str, Option<&Url>)> {
    if let Some(url) = &info.video_url {
        Some(("video", Some(url)))
    } else if let Some(url) = &info.audio_url {
        Some(("audio", Some(url)))
    } else if info.flags.contains(Flags::Image) {
        Some(("image", info.image_url.as_ref()))
    } else {
        None
    }
}

fn describe(info: &ContextMenuElementInformation) -> Value {
    let mut data = json!({ "editable": info.flags.contains(Flags::EditableText) });
    let mut set = |key: &str, value: Option<Value>| {
        if let Some(value) = value {
            data[key] = value;
        }
    };
    set("pageUrl", info.page_url.as_ref().map(|url| json!(url)));
    set("linkUrl", info.link_url.as_ref().map(|url| json!(url)));
    set(
        "selectionText",
        info.selection.as_ref().map(|text| json!(text)),
    );
    if let Some((kind, url)) = media(info) {
        set("mediaType", Some(json!(kind)));
        set("srcUrl", url.map(|url| json!(url)));
    }
    if let Some((document, url)) = &info.frame {
        set("frameId", Some(json!(frame_id(*document, false))));
        set("frameUrl", Some(json!(url)));
    } else {
        set("frameId", Some(json!(0)));
    }
    data
}

fn is_wanted(item: &Map<String, Value>, info: &ContextMenuElementInformation) -> bool {
    let matches = |key: &str, url: Option<&Url>| {
        let patterns = strings(item, key);
        patterns.is_empty()
            || url.is_some_and(|url| {
                parse_patterns(&patterns)
                    .is_ok_and(|patterns| patterns.iter().any(|pattern| pattern.matches(url)))
            })
    };
    let document = info.frame.as_ref().map(|(_, url)| url);
    if !matches("documentUrlPatterns", document.or(info.page_url.as_ref())) {
        return false;
    }
    let wants = |context: &str| contexts(item).any(|wanted| wanted == context || wanted == "all");
    let is_link = info.flags.contains(Flags::Link);
    let is_editable = info.flags.contains(Flags::EditableText);
    let media = media(info);
    if is_link && wants("link") && matches("targetUrlPatterns", info.link_url.as_ref()) {
        return true;
    }
    if let Some((kind, url)) = media
        && wants(kind)
        && matches("targetUrlPatterns", url)
    {
        return true;
    }
    let is_selection = info.selection.is_some();
    is_selection && wants("selection")
        || is_editable && wants("editable")
        || info.frame.is_some() && wants("frame")
        || wants("page") && !is_link && !is_selection && !is_editable && media.is_none()
}

/// Without the `&` that marks a letter for the keyboard, and with the selected text for `%s`.
fn label(title: &str, info: &ContextMenuElementInformation) -> String {
    let mut label = String::new();
    let mut characters = title.chars().peekable();
    while let Some(character) = characters.next() {
        match (character, characters.peek()) {
            ('&', Some('&')) => {
                characters.next();
                label.push('&');
            }
            ('&', _) => {}
            ('%', Some('s')) => {
                characters.next();
                let text = info.selection.as_deref().unwrap_or_default();
                let words: Vec<&str> = text.split_whitespace().collect();
                let text = words.join(" ");
                label.extend(text.chars().take(LONGEST_SELECTION));
                if text.chars().nth(LONGEST_SELECTION).is_some() {
                    label.push('…');
                }
            }
            _ => label.push(character),
        }
    }
    label
}

fn text<'a>(item: &'a Map<String, Value>, key: &str) -> &'a str {
    item.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn is_true(item: &Map<String, Value>, key: &str) -> bool {
    item.get(key) == Some(&Value::Bool(true))
}

fn strings(item: &Map<String, Value>, key: &str) -> Vec<String> {
    let values = item.get(key).and_then(Value::as_array);
    values
        .into_iter()
        .flatten()
        .filter_map(|value| value.as_str().map(str::to_owned))
        .collect()
}

fn contexts(item: &Map<String, Value>) -> impl Iterator<Item = &str> {
    let contexts = item.get("contexts").filter(|contexts| !contexts.is_null());
    // Some extensions give one without an array.
    let several = contexts.and_then(Value::as_array).into_iter().flatten();
    several
        .chain(contexts.filter(|contexts| contexts.is_string()))
        .filter_map(Value::as_str)
        .chain(contexts.is_none().then_some("page"))
}

fn show(id: &Value) -> String {
    id.as_str().map_or_else(|| id.to_string(), str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn menus(items: &[Value]) -> Menus {
        let mut menus = Menus {
            items: Vec::new(),
            saved: None,
        };
        for item in items {
            menus.call("create", std::slice::from_ref(item)).unwrap();
        }
        menus
    }

    fn page() -> ContextMenuElementInformation {
        ContextMenuElementInformation {
            page_url: Url::parse("https://a.example/").ok(),
            ..Default::default()
        }
    }

    fn rows(menus: &Menus, info: &ContextMenuElementInformation) -> Vec<String> {
        let mut entries = Vec::new();
        menus.add_children(
            None,
            0,
            "",
            info,
            &|item| is_wanted(item, info),
            &mut entries,
        );
        let row = |entry: &MenuEntry| {
            let sign = match entry.kind {
                MenuKind::Separator => "-",
                MenuKind::Group => ">",
                MenuKind::Item { is_checked, .. } => ["", "x"][usize::from(is_checked)],
            };
            format!("{}{sign}{}", " ".repeat(entry.depth), entry.label)
        };
        entries.iter().map(row).collect()
    }

    #[test]
    fn fits_the_place() {
        let menus = menus(&[
            json!({ "id": "page", "title": "&Page && more" }),
            json!({ "id": 1, "title": "Link", "contexts": ["link"], "targetUrlPatterns": ["https://b.example/*"] }),
            json!({ "id": "text", "title": "Find “%s”", "contexts": ["selection"] }),
            json!({ "id": "all", "title": "All", "contexts": ["all"], "documentUrlPatterns": ["https://*.example/*"] }),
            json!({ "id": "hidden", "title": "Hidden", "contexts": ["all"], "visible": false }),
        ]);
        assert_eq!(rows(&menus, &page()), ["Page & more", "All"]);
        let link = |url: &str| ContextMenuElementInformation {
            flags: Flags::Link,
            link_url: Url::parse(url).ok(),
            ..page()
        };
        assert_eq!(rows(&menus, &link("https://b.example/")), ["Link", "All"]);
        assert_eq!(rows(&menus, &link("https://c.example/")), ["All"]);
        let selection = ContextMenuElementInformation {
            selection: Some("some\n text".into()),
            ..page()
        };
        assert_eq!(rows(&menus, &selection), ["Find “some text”", "All"]);
    }

    #[test]
    fn fits_the_button() {
        let mut items: Vec<_> = (0..8)
            .map(|id| json!({ "id": id, "title": "Button", "contexts": ["action"] }))
            .collect();
        items.push(json!({ "id": "page", "title": "Page" }));
        let menus = menus(&items);
        assert_eq!(rows(&menus, &page()), ["Page"]);
        let is_wanted = |item: &Map<String, Value>| contexts(item).any(|name| name == "action");
        let mut entries = Vec::new();
        menus.add_children(None, 0, "", &page(), &is_wanted, &mut entries);
        assert_eq!(entries.len(), 8);
    }

    #[test]
    fn has_groups_and_marks() {
        let mut menus = menus(&[
            json!({ "id": "line", "type": "separator" }),
            json!({ "id": "group", "title": "Group" }),
            json!({ "id": "a", "title": "A", "type": "radio", "parentId": "group", "checked": true }),
            json!({ "id": "b", "title": "B", "type": "radio", "parentId": "group" }),
            json!({ "id": "last", "type": "separator", "parentId": "group" }),
            json!({ "id": "c", "title": "C", "type": "checkbox" }),
        ]);
        assert_eq!(rows(&menus, &page()), [">Group", " xA", " B", "C"]);
        let data = menus.click(&json!("b"), &page()).unwrap();
        assert_eq!(data["wasChecked"], false);
        assert_eq!(data["parentMenuItemId"], "group");
        assert_eq!(data["pageUrl"], "https://a.example/");
        menus.click(&json!("c"), &page()).unwrap();
        assert_eq!(rows(&menus, &page()), [">Group", " A", " xB", "xC"]);

        let update = |id: &str, changes: Value| [json!(id), changes];
        let itself = update("group", json!({ "parentId": "a" }));
        assert!(menus.call("update", &itself).is_err());
        let same = json!({ "id": "a", "title": "Again" });
        assert!(menus.call("create", &[same]).is_err());
        assert!(menus.call("remove", &[json!("none")]).is_err());
        let title = update("c", json!({ "title": "D" }));
        menus.call("update", &title).unwrap();
        menus.call("remove", &[json!("group")]).unwrap();
        assert_eq!(rows(&menus, &page()), ["xD"]);
    }
}
