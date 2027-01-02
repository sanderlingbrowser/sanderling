//! What the browser does with bookmarks: the bar, its menus, the star, and the editor.

use std::sync::Arc;
use std::time::Duration;

use percent_encoding::percent_decode_str;
use sanderling::extensions::{BookmarkChange, BookmarkItem};
use serde_json::Value;
use servo::{DevicePoint, WebView};
use url::Url;
use vello_cpu::Pixmap;
use vello_cpu::kurbo::Rect;
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::{KeyEvent, MouseButton};
use winit::keyboard::{Key, NamedKey};

use super::keyboard::Spot;
use super::leaving::Leaving;
use super::print_page::PrintChoice;
use super::tab_menu::TabAction;
use super::{Browser, TextAction, edit};
use crate::address;
use crate::bookmarks::{Bookmarks, Item, Place, Root};
use crate::editor::{Editor, Purpose, Wish};
use crate::keys;
use crate::menu::{Menu, Row, Sign};
use crate::overlay::Room;
use crate::permissions;
use crate::picture;
use crate::private;
use crate::report_page::Kind;
use super::focusing::FocusChoice;
use crate::session::SavedTab;
use crate::strip::{self, BookmarkView, BookmarksView, DropPlace, Target};
use crate::tabs::TabId;

/// More never fit on the bar, also not on the widest screen.
const MOST_ON_BAR: usize = 200;

/// The mouse has to move this far before it takes a bookmark along.
const DRAG_START: f32 = 6.0;

/// What a row of a menu stands for.
#[derive(Clone)]
pub enum Choice {
    Open(Place),
    /// Opens another menu next to this one.
    Folder(Place),
    OpenInNewTab(Place),
    OpenAll(Place),
    Edit(Place),
    Delete(Place),
    Undo,
    /// In a folder, in front of what is at an index there.
    NewFolder(Place, usize),
    /// Shows or hides the bar.
    ToggleBar,
    /// Opens the import from another browser.
    Import,
    /// The folder for the bookmark in the editor.
    MoveTo(Place),
    /// An item of an extension, by its id and that of the extension.
    Extension(String, Value),
    OpenPage(Url),
    /// For the text in the address bar.
    Address(TextAction),
    PasteAndGo,
    /// Opens the menu for the history next to this one.
    History,
    /// Opens the menu for updates next to this one.
    Updates,
    CheckForUpdates,
    /// Opens this part of the settings.
    OpenSettings(&'static str),
    /// Opens the menu with the profiles next to this one.
    Profiles,
    /// By its ID.
    OpenProfile(String),
    ShowDownloads,
    Find,
    SavePage,
    PrintPage,
    /// Shows the story of the page as a book, or the page again.
    Read,
    Watch(TabId, String),
    FullScreen,
    /// Opens or closes the side panel of an extension. By its id, like the next ones.
    SidePanel(String),
    TurnOffExtension(String),
    RemoveExtension(String),
    /// Takes a page out of the history.
    Forget(String),
    /// Opens the page for reporting a problem.
    Report,
    Focus(FocusChoice),
    /// Opens the page with the memory of each site.
    ShowMemory,
    ToggleUpdates,
    WhatsNew,
    Welcome,
    /// Ends the browser and starts the new version with the same tabs.
    Restart,
    ClearHistory(Option<Duration>),
    ToggleHistory,
    HideCompanion,
    /// Turns the ad blocker on or off.
    ToggleAdBlocking,
    /// The same for one site only.
    ToggleAdsOn(String),
    TogglePopUpBlocking,
    TogglePopUpsOn(String),
    AllowPopUpsOn(String),
    ToggleNetworkOn(String),
    /// Opens the menu for what the page's site may do next to this one.
    SitePermission(permissions::Kind),
    /// None is that the site has to ask.
    SetPermission(String, permissions::Kind, Option<bool>),
    /// A window that the page wanted to open.
    OpenBlocked(Url),
    /// None for what is not about one of the tabs.
    Tab(TabAction, Option<TabId>),
    ReopenTab,
    /// Whether it is a private one.
    NewWindow(bool),
    /// Whether the browser starts with the tabs of the last time.
    ToggleReopening,
    ToggleVerticalTabs,
    /// Where Ctrl+Tab goes.
    ToggleTabOrder,
    /// For the window for printing.
    Print(PrintChoice),
}

impl Choice {
    /// Whether it only opens another menu next to its own.
    fn opens_menu(&self) -> bool {
        matches!(
            self,
            Self::Folder(_)
                | Self::History
                | Self::Updates
                | Self::Profiles
                | Self::SitePermission(_)
        )
    }
}

/// A bookmark on the bar that the mouse is pressed on.
pub struct Drag {
    index: usize,
    start: DevicePoint,
    is_moving: bool,
}

impl Browser {
    /// Call this after every change to the bookmarks.
    pub(super) fn bookmarks_changed(&mut self) {
        // They point to places that can be others now.
        self.menus.clear();
        self.drag = None;
        self.drop = None;
        self.bookmark_icons.clear();
        self.is_bookmarked = None;
        self.are_bookmarks_indexed = false;
        let Some(bookmarks) = self.bookmarks.take() else {
            return;
        };
        if self.extensions.wants_bookmarks() {
            let items = |root| for_extensions(bookmarks.items(&Place::root(root)));
            let (bar, other) = (items(Root::Bar), items(Root::Other));
            self.extensions.set_bookmarks(bar, other);
        }
        let scale = self.window.scale_factor();
        let items = bookmarks.items(&Place::root(Root::Bar)).unwrap_or_default();
        let mut views = Vec::new();
        for item in items.iter().take(MOST_ON_BAR) {
            let icon = self.bookmark_icon(item);
            let is_folder = matches!(item, Item::Folder { .. });
            let name = item.title();
            views.push(BookmarkView::new(
                name,
                icon,
                is_folder,
                &mut self.fonts,
                scale,
            ));
        }
        let other = Place::root(Root::Other);
        let has_other = bookmarks
            .items(&other)
            .is_some_and(|items| !items.is_empty());
        self.bookmarks_view = BookmarksView {
            has_more: items.len() > views.len(),
            items: views,
            other: has_other.then(|| {
                let name = bookmarks.folder_name(&other);
                BookmarkView::new(name, None, true, &mut self.fonts, scale)
            }),
        };
        self.bookmarks = Some(bookmarks);
        self.follow_bookmarks_bar();
        self.shared.bookmarks_from.set(Some(self.id));
        self.redraw_strip();
    }

    /// Nobody who is asked for their name needs to be told about bookmarks at the same time, and
    /// the first tab should not jump.
    pub(super) fn follow_bookmarks_bar(&mut self) {
        let is_wanted = self.bookmarks.as_ref().is_some_and(Bookmarks::shows_bar) && !self.is_welcoming()
            && !(self.has_arrived() && self.bookmarks_view.items.is_empty() && self.bookmarks_view.other.is_none());
        if self.tabs.shows_bookmarks.replace(is_wanted) != is_wanted {
            self.tabs.resize();
            self.redraw_strip();
        }
    }

    fn bookmark_icon(&mut self, item: &Item) -> Option<Arc<Pixmap>> {
        let Item::Page {
            url,
            icon: Some(icon),
            ..
        } = item
        else {
            return None;
        };
        if let Some(icon) = self.bookmark_icons.get(url) {
            return icon.clone();
        }
        let size = (strip::ICON * self.window.scale_factor()).round() as u32;
        let picture = picture::from_text(icon, size).map(Arc::new);
        self.bookmark_icons.insert(url.clone(), picture.clone());
        picture
    }

    /// The icon that was kept with the first bookmark of a page.
    pub(super) fn icon_of_bookmark(&mut self, url: &str) -> Option<Arc<Pixmap>> {
        let bookmarks = self.bookmarks.take()?;
        let place = bookmarks.find(url);
        let item = place.and_then(|place| bookmarks.get(&place));
        let icon = item.and_then(|item| self.bookmark_icon(item));
        self.bookmarks = Some(bookmarks);
        icon
    }

    /// Finds out whether the page on the screen is a bookmark, for the star.
    pub(super) fn update_star(&mut self) {
        let url = self.tabs.shown_url().filter(|url| url.scheme() != "about");
        self.is_bookmarked = self
            .bookmarks
            .as_ref()
            .zip(url)
            .map(|(bookmarks, url)| bookmarks.find(url.as_str()).is_some());
    }

    /// Gives bookmarks the icons of the pages that have been opened.
    pub(super) fn update_bookmark_icons(&mut self) {
        let pages = self.tabs.new_icons.take();
        for (url, page) in &pages {
            self.keep_page_icon(url, page);
        }
        if private::is_private() {
            // A new icon would show that someone was there.
            return;
        }
        let Some(bookmarks) = &mut self.bookmarks else {
            return;
        };
        let mut is_changed = false;
        for (url, page) in pages {
            is_changed |= bookmarks.set_icon(url.as_str(), || icon_text(&page));
        }
        // A menu that is open gets them the next time, and does not close now.
        if is_changed && self.menus.is_empty() && self.drag.is_none() {
            self.bookmarks_changed();
        }
    }

    /// Reads bookmarks that another window of the browser has changed.
    pub(super) fn refresh_bookmarks(&mut self) {
        if self.bookmarks.as_mut().is_some_and(Bookmarks::refresh) {
            self.editor = None;
            self.bookmarks_changed();
        }
    }

    /// Does to the bookmarks what extensions have done to theirs.
    pub(super) fn update_from_extensions(&mut self) {
        let changes = self.extensions.take_bookmark_changes();
        let Some(bookmarks) = self.bookmarks.as_mut().filter(|_| !changes.is_empty()) else {
            return;
        };
        for change in changes {
            match change {
                BookmarkChange::Insert { place, item } => {
                    if let Some((folder, index)) = place_of(&place).and_then(|p| p.parent()) {
                        bookmarks.insert(&folder, index, from_extension(item));
                    }
                }
                BookmarkChange::Edit { place, title, url } => {
                    if let Some(place) = place_of(&place) {
                        bookmarks.edit(&place, &title, url.as_deref());
                    }
                }
                BookmarkChange::Move { from, to } => {
                    if let (Some(from), Some(to)) = (place_of(&from), place_of(&to)) {
                        bookmarks.put_elsewhere(&from, &to);
                    }
                }
                BookmarkChange::Remove { place } => {
                    if let Some(place) = place_of(&place) {
                        bookmarks.delete(&place);
                    }
                }
            }
        }
        self.editor = None;
        self.bookmarks_changed();
        self.update_star();
    }

    pub(super) fn toggle_bar(&mut self) {
        self.close_popup();
        self.close_lists();
        if let Some(bookmarks) = &mut self.bookmarks {
            bookmarks.show_bar(!bookmarks.shows_bar());
            self.bookmarks_changed();
        }
        self.shared.are_settings_stale.set(true);
    }

    // Opening

    fn open_bookmark(&mut self, place: &Place, in_new_tab: bool) {
        let item = self.bookmarks.as_ref().and_then(|all| all.get(place));
        let Some(Item::Page { url, .. }) = item else {
            return;
        };
        let Ok(url) = Url::parse(url) else { return };
        if url.scheme() == "javascript" {
            // A small program to use on a page.
            if let Some(page) = self.tabs.page() {
                let script = percent_decode_str(&url[url::Position::BeforePath..]);
                let script = script.decode_utf8_lossy().into_owned();
                self.tabs.note_action();
                page.evaluate_javascript(script, |_| {});
            }
        } else if in_new_tab {
            self.tabs.open(Some(url), false);
        } else {
            self.load(url);
            self.focus_address(false);
        }
    }

    /// The pages in a folder, without those in folders inside it.
    fn pages(&self, folder: &Place) -> Vec<(Url, String)> {
        let items = self.bookmarks.as_ref().and_then(|all| all.items(folder));
        items
            .unwrap_or_default()
            .iter()
            .filter_map(|item| match item {
                Item::Page { title, url, .. } => Some((Url::parse(url).ok()?, title.clone())),
                Item::Folder { .. } => None,
            })
            .filter(|(url, _)| url.scheme() != "javascript")
            .collect()
    }

    /// Only the first loads now, and the others when they are looked at.
    fn open_all(&mut self, folder: &Place) {
        let first = self.tabs.count();
        for (url, title) in self.pages(folder) {
            self.tabs.open_later(SavedTab {
                url,
                title,
                color: None,
                is_pinned: false,
            });
        }
        self.tabs.activate(first);
    }

    // Menus

    fn rows(&mut self, folder: &Place, first: usize) -> Vec<Row<Choice>> {
        let Some(bookmarks) = self.bookmarks.take() else {
            return Vec::new();
        };
        let mut rows = Vec::new();
        let items = bookmarks.items(folder).unwrap_or_default();
        for (index, item) in items.iter().enumerate().skip(first) {
            let place = folder.child(index);
            rows.push(match item {
                Item::Folder { title, .. } => Row::new(title, Choice::Folder(place))
                    .with_sign(Sign::Folder)
                    .with_arrow(),
                Item::Page { title, url, .. } => {
                    let name = if title.is_empty() { url } else { title };
                    let icon = self.bookmark_icon(item);
                    Row::new(name, Choice::Open(place)).with_sign(Sign::Page(icon))
                }
            });
        }
        self.bookmarks = Some(bookmarks);
        if rows.is_empty() {
            rows.push(Row::new("Empty", None));
        }
        let pages = self.pages(folder).len();
        if first == 0 && pages > 1 {
            rows.push(Row::separator());
            let name = format!("Open all {pages} in new tabs");
            rows.push(Row::new(&name, Choice::OpenAll(folder.clone())));
        }
        rows
    }

    pub(super) fn open_menu(&mut self, rows: Vec<Row<Choice>>, anchor: Rect, is_beside: bool) {
        let room = self.window_room();
        let menu = Menu::new(
            self.context.clone(),
            rows,
            anchor,
            is_beside,
            &mut self.fonts,
            room,
        );
        self.menus.push(menu);
        self.window.request_redraw();
    }

    /// Opens the menu under a folder on the bar.
    fn open_from_bar(&mut self, target: Target) {
        let scale = self.window.scale_factor();
        let (area, shown) = self.with_view(|view, _| {
            let area = view.bookmark_area(target);
            (area, view.shown_bookmarks())
        });
        let Some(area) = area else { return };
        let bar = Place::root(Root::Bar);
        let rows = match target {
            Target::Bookmark(index) => self.rows(&bar.child(index), 0),
            Target::MoreBookmarks => self.rows(&bar, shown),
            _ => self.rows(&Place::root(Root::Other), 0),
        };
        self.panel_from = Some(target);
        self.open_menu(rows, strip::scaled(area, scale), false);
    }

    /// Opens the folder that is chosen in a menu, if it is one and not open already.
    pub(super) fn open_chosen_folder(&mut self, level: usize) -> bool {
        let Some(menu) = self.menus.get_mut(level) else {
            return false;
        };
        let choice = menu.chosen().filter(|choice| choice.opens_menu());
        let (Some(choice), Some(area)) = (choice.cloned(), menu.chosen_area()) else {
            return false;
        };
        if menu.opened != menu.chosen_index() {
            menu.opened = menu.chosen_index();
            self.menus.truncate(level + 1);
            let rows = match choice {
                Choice::Folder(folder) => self.rows(&folder, 0),
                Choice::Updates => self.update_rows(),
                Choice::Profiles => self.profile_rows(),
                Choice::SitePermission(kind) => self.permission_rows(kind),
                _ => self.history_rows(),
            };
            self.open_menu(rows, area, true);
        }
        true
    }

    /// Opens what the right mouse button does with a bookmark, or with an empty part of the bar.
    fn open_context_menu(&mut self, place: Option<Place>) {
        let corner = (f64::from(self.cursor.x), f64::from(self.cursor.y));
        self.open_context_menu_at(place, corner);
    }

    fn open_context_menu_at(&mut self, place: Option<Place>, (x, y): (f64, f64)) {
        let Some(bookmarks) = &self.bookmarks else {
            return;
        };
        let mut rows = Vec::new();
        let item = place.as_ref().and_then(|place| bookmarks.get(place));
        let bar = Place::root(Root::Bar);
        let end = bookmarks.items(&bar).map_or(0, <[Item]>::len);
        let (folder, index) = match &place {
            Some(place) => place.parent().unwrap_or((place.clone(), usize::MAX)),
            None => (bar, end),
        };
        if let (Some(item), Some(place)) = (item, &place) {
            match item {
                Item::Page { .. } => {
                    rows.push(Row::new(
                        "Open in new tab",
                        Choice::OpenInNewTab(place.clone()),
                    ));
                    rows.push(Row::separator());
                    rows.push(Row::new("Edit…", Choice::Edit(place.clone())));
                }
                Item::Folder { .. } => {
                    let has_pages = !self.pages(place).is_empty();
                    let open_all = has_pages.then(|| Choice::OpenAll(place.clone()));
                    rows.push(Row::new("Open all in new tabs", open_all));
                    rows.push(Row::separator());
                    rows.push(Row::new("Rename…", Choice::Edit(place.clone())));
                }
            }
            rows.push(Row::new("Delete", Choice::Delete(place.clone())));
        }
        if bookmarks.can_undo() {
            rows.push(Row::new("Undo delete", Choice::Undo));
        }
        if !rows.is_empty() {
            rows.push(Row::separator());
        }
        rows.push(Row::new("New folder…", Choice::NewFolder(folder, index)));
        rows.push(Row::separator());
        let can_import = self.data.is_some();
        rows.push(Row::new(
            "Import from Brave or Chrome…",
            can_import.then_some(Choice::Import),
        ));
        let verb = if bookmarks.shows_bar() {
            "Hide"
        } else {
            "Show"
        };
        let name = format!("{verb} bookmarks bar (Ctrl+Shift+B)");
        rows.push(Row::new(&keys::label(&name), Choice::ToggleBar));
        self.open_menu(rows, Rect::new(x, y, x, y), false);
    }

    pub(super) fn choose(&mut self, choice: Choice, in_new_tab: bool) {
        if let Choice::MoveTo(folder) = choice {
            self.menus.clear();
            if let (Some(editor), Some(bookmarks)) = (&mut self.editor, &self.bookmarks) {
                let name = bookmarks.folder_name(&folder).to_owned();
                editor.set_folder(folder, name);
            }
            self.window.request_redraw();
            return;
        }
        self.close_popup();
        match choice {
            Choice::Open(place) => self.open_bookmark(&place, in_new_tab),
            Choice::OpenInNewTab(place) => self.open_bookmark(&place, true),
            Choice::OpenAll(folder) => self.open_all(&folder),
            Choice::Edit(place) => self.open_editor(place, "Edit bookmark"),
            Choice::Delete(place) => {
                if let Some(bookmarks) = &mut self.bookmarks {
                    bookmarks.delete(&place);
                }
                self.bookmarks_changed();
            }
            Choice::Import => self.show_import(),
            Choice::Undo => {
                if let Some(bookmarks) = &mut self.bookmarks {
                    bookmarks.undo();
                }
                self.bookmarks_changed();
            }
            Choice::NewFolder(folder, index) => {
                let purpose = Purpose::NewFolder(folder, index);
                let right = f64::from(self.cursor.x) + 170.0 * self.window.scale_factor();
                self.show_editor("New folder", purpose, "New folder", None, None, right);
            }
            Choice::ToggleBar => self.toggle_bar(),
            Choice::Extension(extension, item) => self.click_button_menu(&extension, &item),
            Choice::OpenPage(url) => {
                self.tabs.open(Some(url), true);
            }
            Choice::Address(action) => self.edit_address(action),
            Choice::PasteAndGo => self.paste_and_go(),
            Choice::ClearHistory(last) => self.clear_history(last),
            Choice::ToggleHistory => self.toggle_history(),
            Choice::HideCompanion => self.set_companion(false),
            Choice::CheckForUpdates => self.check_for_updates(),
            Choice::ToggleUpdates => self.toggle_updates(),
            Choice::WhatsNew => self.show_news(),
            Choice::Welcome => self.show_welcome(),
            Choice::Focus(choice) => self.choose_focus(choice),
            Choice::Report => self.report_problem(Kind::Site),
            Choice::ShowMemory => self.open_memory(),
            Choice::Restart => self.leave(Leaving::Restart),
            Choice::OpenSettings(part) => self.open_settings(part),
            Choice::OpenProfile(id) => self.open_profile(&id),
            Choice::ShowDownloads => self.show_downloads(),
            Choice::Find => self.open_find_bar(),
            Choice::SavePage => self.save_page(),
            Choice::PrintPage => self.print_page(),
            Choice::Read => self.toggle_reader(),
            Choice::Watch(tab, url) => self.watch(tab, url),
            Choice::FullScreen => self.tabs.set_fullscreen(!self.tabs.is_fullscreen.get()),
            Choice::SidePanel(id) => self.toggle_side_panel(&id),
            Choice::TurnOffExtension(id) => self.turn_off_extension(&id),
            Choice::RemoveExtension(id) => self.ask_to_remove(&id),
            Choice::Forget(url) => self.forget_page(&url),
            Choice::ToggleAdBlocking => self.toggle_ad_blocking(),
            Choice::ToggleAdsOn(site) => self.toggle_ads_on(site),
            Choice::TogglePopUpBlocking => self.toggle_pop_up_blocking(),
            Choice::TogglePopUpsOn(site) => self.toggle_pop_ups_on(site),
            Choice::AllowPopUpsOn(site) => self.allow_pop_ups_on(site),
            Choice::ToggleNetworkOn(site) => self.toggle_network_on(site),
            Choice::SetPermission(site, kind, choice) => self.set_permission(&site, kind, choice),
            Choice::OpenBlocked(url) => self.tabs.open_blocked(url),
            Choice::Tab(action, tab) => self.use_tab_menu(action, tab),
            Choice::ReopenTab => self.reopen_tab(),
            Choice::NewWindow(is_private) => self.open_window(None, is_private),
            Choice::ToggleReopening => self.toggle_reopening(),
            Choice::ToggleVerticalTabs => self.toggle_vertical_tabs(),
            Choice::ToggleTabOrder => self.toggle_tab_order(),
            Choice::Print(choice) => self.choose_for_printing(choice),
            Choice::Folder(_)
            | Choice::History
            | Choice::Updates
            | Choice::Profiles
            | Choice::SitePermission(_)
            | Choice::MoveTo(_) => {}
        }
    }

    pub(super) fn menu_key(&mut self, event: &KeyEvent) {
        let level = self.menus.len().saturating_sub(1);
        let Some(menu) = self.menus.last_mut() else {
            return;
        };
        match &event.logical_key {
            Key::Named(NamedKey::ArrowDown) => menu.step(true),
            Key::Named(NamedKey::ArrowUp) => menu.step(false),
            Key::Named(NamedKey::Home) => menu.step_to_end(false),
            Key::Named(NamedKey::End) => menu.step_to_end(true),
            Key::Named(NamedKey::ContextMenu) => self.open_menu_of_row(),
            Key::Named(NamedKey::F10) if self.modifiers.shift_key() => self.open_menu_of_row(),
            Key::Character(letter) if keys::types_letters(self.modifiers) => menu.step_to(letter),
            Key::Named(NamedKey::ArrowLeft) if level > 0 => {
                self.menus.pop();
                if let Some(menu) = self.menus.last_mut() {
                    menu.opened = None;
                }
            }
            Key::Named(key @ (NamedKey::ArrowRight | NamedKey::Enter | NamedKey::Space)) => {
                let choice = menu.chosen().cloned();
                if self.open_chosen_folder(level) {
                    if let Some(menu) = self.menus.last_mut() {
                        menu.step(true);
                    }
                } else if let (NamedKey::Enter | NamedKey::Space, Some(choice)) = (key, choice) {
                    self.leave_button();
                    self.choose(choice, keys::has_command(self.modifiers));
                }
            }
            _ => {}
        }
        self.window.request_redraw();
    }

    /// Gives the keys back to the page once something was chosen in the menu of a button.
    pub(super) fn leave_button(&mut self) {
        if matches!(self.focus, Some(Spot::Tab(_) | Spot::Bar(_))) && self.editor.is_none() {
            self.focus_page();
        }
    }

    /// Opens what the right mouse button opens for the chosen row, if that is a bookmark.
    fn open_menu_of_row(&mut self) {
        let menu = self.menus.last();
        let row = menu.and_then(|menu| menu.chosen().cloned().zip(menu.chosen_area()));
        if let Some((Choice::Open(place) | Choice::Folder(place), area)) = row {
            self.open_context_menu_at(Some(place), (area.x0 + 20.0, area.y1));
            self.choose_first();
        }
    }

    // The editor

    /// Makes the page a bookmark if it is not one, and shows it in the editor.
    pub(super) fn bookmark_page(&mut self) {
        let Some(url) = self.tabs.shown_url() else { return };
        self.close_popup();
        self.update_star();
        let Some(is_bookmarked) = self.is_bookmarked else {
            return;
        };
        let icon = self.tabs.page().and_then(|page| icon_text(&page));
        let title = self.tabs.title();
        let Some(bookmarks) = &mut self.bookmarks else {
            return;
        };
        let (place, heading) = if is_bookmarked {
            (bookmarks.find(url.as_str()), "Bookmark")
        } else {
            let item = Item::Page {
                title,
                url: url.into(),
                icon,
            };
            // Where the last one went, as long as that folder is where it was.
            let folder = self.last_folder.clone();
            let folder = folder.filter(|folder| bookmarks.items(folder).is_some());
            let folder = folder.unwrap_or(Place::root(Root::Bar));
            let place = bookmarks.insert(&folder, usize::MAX, item);
            (place, "Bookmark added")
        };
        self.bookmarks_changed();
        self.update_star();
        if let Some(place) = place {
            self.panel_from = Some(Target::Star);
            self.open_editor(place, heading);
        }
    }

    fn open_editor(&mut self, place: Place, heading: &'static str) {
        let Some(bookmarks) = &self.bookmarks else {
            return;
        };
        let Some(item) = bookmarks.get(&place).cloned() else {
            return;
        };
        let folder = place
            .parent()
            .map(|(folder, _)| (folder.clone(), bookmarks.folder_name(&folder).to_owned()));
        let scale = self.window.scale_factor();
        let right = if self.panel_from == Some(Target::Star) {
            let star = self.with_view(|view, _| view.star_area());
            star.map_or(f64::MAX, |star| (star.x1 + 5.0) * scale)
        } else {
            f64::from(self.cursor.x) + 170.0 * scale
        };
        let purpose = Purpose::Edit(place);
        match item {
            Item::Page { title, url, .. } => {
                self.show_editor(heading, purpose, &title, Some(&url), folder, right);
            }
            Item::Folder { title, .. } => {
                self.show_editor("Rename folder", purpose, &title, None, None, right);
            }
        }
    }

    fn show_editor(
        &mut self,
        heading: &'static str,
        purpose: Purpose,
        name: &str,
        address: Option<&str>,
        folder: Option<(Place, String)>,
        right: f64,
    ) {
        if self.tabs.is_fullscreen.get() {
            return;
        }
        let room = self.toolbar_room();
        let editor = Editor::new(
            self.context.clone(),
            heading,
            purpose,
            name,
            address,
            folder,
            right,
            room,
        );
        // Where the window of an input method goes.
        let area = editor.area();
        self.window.set_ime_cursor_area(
            PhysicalPosition::new(area.x0, area.y0),
            PhysicalSize::new(area.width(), area.height()),
        );
        self.editor = Some(editor);
        self.window.request_redraw();
    }

    /// Does what the editor says.
    pub(super) fn apply_editor(&mut self, editor: Editor) {
        let Some(bookmarks) = &mut self.bookmarks else {
            return;
        };
        let title = editor.name.text().trim().to_owned();
        match editor.purpose {
            Purpose::Edit(place) => {
                let url = editor.address.and_then(|address| {
                    let text = address.text().trim();
                    Url::parse(text).ok().or_else(|| address::parse(text))
                });
                // Without a usable address the old one stays.
                bookmarks.edit(&place, &title, url.as_ref().map(Url::as_str));
                if let Some((folder, _)) = editor.folder
                    && place.parent().is_none_or(|(before, _)| before != folder)
                {
                    bookmarks.relocate(&place, &folder, usize::MAX);
                    self.last_folder = Some(folder);
                }
            }
            Purpose::NewFolder(folder, index) => {
                let title = if title.is_empty() {
                    "New folder".into()
                } else {
                    title
                };
                let items = Vec::new();
                bookmarks.insert(&folder, index, Item::Folder { title, items });
            }
        }
        self.bookmarks_changed();
        self.update_star();
    }

    fn use_editor(&mut self, wish: Wish) {
        match wish {
            Wish::Nothing => {}
            Wish::Done => {
                self.close_popup();
            }
            Wish::Remove => {
                let editor = self.editor.take();
                if let (Some(editor), Some(bookmarks)) = (editor, &mut self.bookmarks)
                    && let Purpose::Edit(place) = editor.purpose
                {
                    bookmarks.delete(&place);
                    self.bookmarks_changed();
                    self.update_star();
                }
                self.close_popup();
            }
            Wish::Folders(area) => {
                let Some(bookmarks) = &self.bookmarks else {
                    return;
                };
                let rows = bookmarks
                    .folders()
                    .into_iter()
                    .map(|folder| {
                        let depth = folder.steps.len();
                        Row::new(bookmarks.folder_name(&folder), Choice::MoveTo(folder))
                            .with_sign(Sign::Folder)
                            .with_depth(depth)
                    })
                    .collect();
                self.open_menu(rows, area, false);
            }
        }
        self.window.request_redraw();
    }

    pub(super) fn editor_key(&mut self, event: &KeyEvent) {
        let Some(editor) = &mut self.editor else {
            return;
        };
        match &event.logical_key {
            Key::Named(NamedKey::Enter) => self.use_editor(Wish::Done),
            _ => {
                edit(editor.field(), event, self.modifiers);
            }
        }
        self.window.request_redraw();
    }

    // The mouse

    /// The mouse was pressed while a menu or the editor may be open. Returns whether that was all
    /// it was for.
    pub(super) fn press_on_panels(&mut self, button: MouseButton) -> bool {
        if self.menus.is_empty() && self.editor.is_none() {
            return false;
        }
        let cursor = self.cursor;
        if let Some(level) = self.menus.iter().rposition(|menu| menu.contains(cursor)) {
            let Some(choice) = self.menus[level].chosen().cloned() else {
                return true;
            };
            let in_new_tab = button == MouseButton::Middle || keys::has_command(self.modifiers);
            match (choice, button) {
                (Choice::Open(place) | Choice::Folder(place), MouseButton::Right) => {
                    self.menus.truncate(level + 1);
                    self.open_context_menu(Some(place));
                }
                (Choice::Folder(place), MouseButton::Middle) => {
                    self.choose(Choice::OpenAll(place), true);
                }
                (choice, _) if choice.opens_menu() => {
                    self.open_chosen_folder(level);
                }
                (_, MouseButton::Right) => {}
                (choice, _) => self.choose(choice, in_new_tab),
            }
            return true;
        }
        if let Some(editor) = &mut self.editor
            && editor.contains(cursor)
        {
            self.menus.clear();
            if button == MouseButton::Left {
                let wish = editor.click(cursor, &mut self.fonts);
                self.use_editor(wish);
            }
            return true;
        }
        // A second click on what opened it only closes it.
        let from = self.panel_from;
        let is_context_menu = self.editor.is_none() && from.is_none();
        self.close_popup();
        button == MouseButton::Left && (is_context_menu || from.is_some() && self.target() == from)
    }

    /// Returns whether the mouse is on a menu or on the editor.
    pub(super) fn point_at_panels(&mut self) -> bool {
        let cursor = self.cursor;
        if let Some(level) = self.menus.iter().rposition(|menu| menu.contains(cursor)) {
            if self.menus[level].mouse_moved(cursor) {
                self.open_chosen_folder(level);
                self.window.request_redraw();
            }
            return true;
        }
        let Some(editor) = &mut self.editor else {
            return false;
        };
        if editor.mouse_moved(cursor) {
            self.window.request_redraw();
        }
        editor.contains(cursor)
    }

    pub(super) fn scroll_menu(&mut self, pixels: f64) -> bool {
        let cursor = self.cursor;
        let Some(level) = self.menus.iter().rposition(|menu| menu.contains(cursor)) else {
            return false;
        };
        self.menus.truncate(level + 1);
        let menu = &mut self.menus[level];
        menu.opened = None;
        menu.scroll(pixels);
        menu.mouse_moved(cursor);
        self.window.request_redraw();
        true
    }

    /// Does what a click on the bar or on the star is for. Returns whether it was on those.
    pub(super) fn click_bar(&mut self, target: Target, button: MouseButton) -> bool {
        let place = match target {
            Target::Bookmark(index) => Some(Place::root(Root::Bar).child(index)),
            Target::OtherBookmarks => Some(Place::root(Root::Other)),
            Target::MoreBookmarks | Target::BookmarksBar => None,
            Target::Star => {
                if button == MouseButton::Left {
                    self.bookmark_page();
                }
                return true;
            }
            _ => return false,
        };
        match (button, target) {
            (MouseButton::Right, _) => self.open_context_menu(place),
            (MouseButton::Left, Target::Bookmark(index)) => {
                // What happens depends on whether the mouse moves before it lets go.
                self.drag = Some(Drag {
                    index,
                    start: self.cursor,
                    is_moving: false,
                });
            }
            (MouseButton::Left, Target::MoreBookmarks | Target::OtherBookmarks) => {
                self.open_from_bar(target);
            }
            // An empty bar says that a click there does this.
            (MouseButton::Left, Target::BookmarksBar) if self.has_no_bookmarks() => {
                self.show_import();
            }
            (MouseButton::Middle, _) => {
                if let Some(place) = place {
                    self.open_bookmark_or_all(place, true);
                }
            }
            _ => {}
        }
        true
    }

    pub(super) fn has_no_bookmarks(&self) -> bool {
        self.bookmarks.as_ref().is_some_and(|bookmarks| {
            let is_empty = |root| {
                bookmarks
                    .items(&Place::root(root))
                    .is_none_or(<[_]>::is_empty)
            };
            is_empty(Root::Bar) && is_empty(Root::Other)
        })
    }

    fn open_bookmark_or_all(&mut self, place: Place, in_new_tab: bool) {
        let bookmarks = self.bookmarks.as_ref();
        if bookmarks.is_some_and(|all| all.items(&place).is_some()) {
            if !self.pages(&place).is_empty() {
                self.open_all(&place);
            }
        } else {
            self.open_bookmark(&place, in_new_tab);
        }
    }

    pub(super) fn drag_bookmark(&mut self) {
        let Some(drag) = &mut self.drag else { return };
        let moved = self.cursor - drag.start;
        drag.is_moving |= moved.x.abs().max(moved.y.abs()) > DRAG_START;
        if !drag.is_moving {
            return;
        }
        let index = drag.index;
        let scale = self.window.scale_factor();
        let (x, y) = (
            f64::from(self.cursor.x) / scale,
            f64::from(self.cursor.y) / scale,
        );
        let drop = self.with_view(|view, _| view.drop_at(x, y));
        // Not into itself, and not to where it is.
        let drop = drop.filter(|drop| match *drop {
            DropPlace::Into(folder) => folder != index,
            DropPlace::Before(next) => next != index && next != index + 1,
            DropPlace::IntoOther => true,
        });
        if self.drop != drop {
            self.drop = drop;
            self.redraw_strip();
        }
    }

    /// The mouse let go of a bookmark on the bar.
    pub(super) fn release_bookmark(&mut self, drag: Drag) {
        let bar = Place::root(Root::Bar);
        let place = bar.child(drag.index);
        let drop = self.drop.take();
        if drag.is_moving {
            let (folder, index) = match drop {
                None => return self.redraw_strip(),
                Some(DropPlace::Before(index)) => (bar, index),
                Some(DropPlace::Into(index)) => (bar.child(index), usize::MAX),
                Some(DropPlace::IntoOther) => (Place::root(Root::Other), usize::MAX),
            };
            if let Some(bookmarks) = &mut self.bookmarks {
                bookmarks.relocate(&place, &folder, index);
            }
            self.bookmarks_changed();
            return;
        }
        self.press_bookmark(drag.index);
    }

    /// Opens a bookmark or a folder on the bar.
    pub(super) fn press_bookmark(&mut self, index: usize) {
        let place = Place::root(Root::Bar).child(index);
        let bookmarks = self.bookmarks.as_ref();
        if bookmarks.is_some_and(|all| all.items(&place).is_some()) {
            self.open_from_bar(Target::Bookmark(index));
        } else {
            self.open_bookmark(&place, keys::has_command(self.modifiers));
        }
    }

    /// Gives a bookmark on the bar the place of a neighbour. Returns whether there is one.
    pub(super) fn move_bookmark(&mut self, from: usize, to: usize) -> bool {
        let bar = Place::root(Root::Bar);
        let Some(bookmarks) = &mut self.bookmarks else {
            return false;
        };
        let count = bookmarks.items(&bar).map_or(0, <[Item]>::len);
        if from >= count || to >= count {
            return false;
        }
        // In front of what is at an index before anything has moved.
        let before = if to > from { to + 1 } else { to };
        bookmarks.relocate(&bar.child(from), &bar, before);
        self.bookmarks_changed();
        true
    }

    /// The window as it is for what opens under the address bar.
    pub(super) fn toolbar_room(&self) -> Room {
        Room {
            top: f64::from(self.tabs.toolbar_height()),
            ..self.window_room()
        }
    }
}

fn icon_text(page: &WebView) -> Option<String> {
    picture::to_text(&*page.favicon()?, picture::SMALL)
}

/// Without icons, which extensions do not get.
fn for_extensions(items: Option<&[Item]>) -> Vec<BookmarkItem> {
    let items = items.unwrap_or_default().iter();
    items
        .map(|item| match item {
            Item::Folder { title, items } => BookmarkItem {
                title: title.clone(),
                url: None,
                children: for_extensions(Some(items)),
            },
            Item::Page { title, url, .. } => BookmarkItem {
                title: title.clone(),
                url: Some(url.clone()),
                children: Vec::new(),
            },
        })
        .collect()
}

fn from_extension(item: BookmarkItem) -> Item {
    match item.url {
        Some(url) => Item::Page {
            title: item.title,
            url,
            icon: None,
        },
        None => Item::Folder {
            title: item.title,
            items: item.children.into_iter().map(from_extension).collect(),
        },
    }
}

fn place_of(steps: &[usize]) -> Option<Place> {
    let (root, steps) = steps.split_first()?;
    let root = match root {
        0 => Root::Bar,
        _ => Root::Other,
    };
    let steps = steps.to_vec();
    Some(Place { root, steps })
}
