//! What screen readers are told about everything around the page: what there is, where it is, what
//! it says, and what can be done with it. All of it comes from the same lists that the keyboard goes
//! through, so nothing can be used in one way only.

use servo::accesskit::{
    Action, ActionData, ActionRequest, HasPopup, Live, Node, NodeId, Orientation, Rect as Bounds,
    Role, TextDirection, TextPosition, TextSelection, Toggled,
};
use vello_cpu::kurbo::Rect;
use winit::event::MouseButton;

use super::keyboard::{Panel, Spot};
use super::window_frame::is_window_button;
use super::{Browser, overlay};
use crate::full_screen_note;
use crate::overlay::Outcome;
use crate::parts::{Kind, Part};
use crate::strip::Target;
use crate::tabs::TabId;
use crate::text_field::TextField;

/// Something of the browser's own, and what is in it.
pub(super) struct Item {
    pub key: Key,
    /// Without its children. The positions of a selection in it name no real node: they stand for the
    /// one with `Key::Letters`, which is the only child of a text box.
    pub node: Node,
    pub children: Vec<Item>,
}

/// Stays the same as long as the thing is there.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Key {
    Tabs,
    Toolbar,
    Bookmarks,
    /// The buttons for the window itself.
    Frame,
    FrameButton(Target),
    Panel(Panel),
    /// Something that the keys can go to, or a part of a panel.
    Spot(Spot),
    CloseTab(TabId),
    /// What is in a text box.
    Letters(Spot),
    /// What the developer tools have written.
    Log,
    PrivateNote,
    SandboxNote,
    FullScreenNote,
}

/// Stands for the node with the letters of the text box that it is in.
const LETTERS: NodeId = NodeId(0);

impl Browser {
    /// Everything around the page, as it is now.
    pub(super) fn interface_items(&mut self) -> Vec<Item> {
        let mut items = Vec::new();
        if self.tabs.strip_height() > 0 {
            items.push(self.tab_items());
            items.push(self.toolbar_items());
            items.extend(self.bookmark_items());
            items.extend(self.frame_items());
        }
        items.extend(self.notes());
        let panels = [
            Panel::Start,
            Panel::DevTools,
            Panel::Overlay,
            Panel::Password,
            Panel::Passkey,
            Panel::Find,
            Panel::Notice,
            Panel::Reading,
            Panel::Suggestions,
            Panel::Notices,
            Panel::Downloads,
            Panel::Editor,
            Panel::Printing,
            Panel::Import,
        ];
        items.extend(
            panels
                .into_iter()
                .filter_map(|panel| self.panel_item(panel)),
        );
        items.extend((0..self.menus.len()).filter_map(|level| self.panel_item(Panel::Menu(level))));
        items
    }

    /// What the keys go to. None if that is the page.
    pub(super) fn interface_focus(&self) -> Option<Key> {
        let chosen = |panel| {
            let parts = self.parts(panel).into_iter();
            let mut chosen = parts.filter(|part| is_chosen(&part.kind));
            chosen
                .next()
                .map(|part| Key::Spot(Spot::Part(panel, part.id)))
        };
        if let Some(level) = self.menus.len().checked_sub(1) {
            let menu = Panel::Menu(level);
            return Some(chosen(menu).unwrap_or(Key::Panel(menu)));
        }
        if self.popup.is_some() {
            return None;
        }
        if self.is_address_focused && self.editor.is_none() {
            let address = Key::Spot(Spot::Bar(Target::Address));
            // As long as the user types, a screen reader says the letters.
            let is_in_list = self
                .suggestions
                .as_ref()
                .is_some_and(|list| list.is_stepped());
            let entry = is_in_list.then(|| chosen(Panel::Suggestions)).flatten();
            return Some(entry.unwrap_or(address));
        }
        if let Some(panel) = self.key_panel() {
            return match self.part_with_keys(panel) {
                Some(id) => Some(Key::Spot(Spot::Part(panel, id))),
                None if panel == Panel::Start => None,
                None => Some(Key::Panel(panel)),
            };
        }
        if self.focus.is_some() {
            return self.focus.map(Key::Spot);
        }
        if self.shown_overlay().is_some() {
            return Some(chosen(Panel::Overlay).unwrap_or(Key::Panel(Panel::Overlay)));
        }
        let is_in_panel = self.has_devtools_focus();
        is_in_panel.then_some(Key::Spot(Spot::Part(Panel::DevTools, 0)))
    }

    /// Does what a screen reader asks for. Returns whether there was anything to do.
    pub(super) fn interface_action(&mut self, key: Key, request: &ActionRequest) -> bool {
        self.mend_focus();
        let is_done = match key {
            Key::Spot(spot) => self.act_on(spot, request),
            Key::CloseTab(tab) if request.action == Action::Click => {
                let index = self.tabs.index_of(tab);
                index.map(|index| self.close_tabs([index])).is_some()
            }
            Key::FrameButton(target) if request.action == Action::Click => {
                self.use_window_button(target);
                true
            }
            Key::Letters(spot) if request.action == Action::SetTextSelection => {
                self.act_on(spot, request)
            }
            _ => false,
        };
        if is_done {
            self.mend_focus();
            self.redraw_strip();
        }
        is_done
    }

    fn act_on(&mut self, spot: Spot, request: &ActionRequest) -> bool {
        if let Spot::Part(panel, id) = spot {
            let parts = self.parts(panel).into_iter();
            let Some(part) = parts.filter(|part| part.id == id && part.is_enabled).next() else {
                return false;
            };
            return match part.kind {
                Kind::Row(_) => self.act_on_row(panel, id, request.action),
                _ => self.act_on_part(panel, &part, request),
            };
        }
        if self.place_of(spot).is_none() && !matches!(spot, Spot::Tab(_)) {
            return false;
        }
        match (request.action, &request.data) {
            (Action::Focus, _) => self.focus_on(spot),
            (Action::Click, _) => match spot {
                // Also one that does not show now.
                Spot::Tab(tab) => match self.tabs.index_of(tab) {
                    Some(index) => self.tabs.activate(index),
                    None => return false,
                },
                spot => self.press_spot(spot, MouseButton::Left),
            },
            (Action::Expand, _) => self.press_spot(spot, MouseButton::Left),
            (Action::Collapse, _) => _ = self.close_popup(),
            (Action::ShowContextMenu, _) => {
                if matches!(spot, Spot::Tab(_)) {
                    // It has to show first, as the menu opens at it.
                    self.focus_on(spot);
                }
                match spot {
                    Spot::Bar(Target::Address) => {
                        self.open_address_menu(None);
                        self.choose_first();
                    }
                    spot => self.press_spot(spot, MouseButton::Right),
                }
            }
            (Action::SetValue, Some(ActionData::Value(text))) if is_address(spot) => {
                self.focus_address(true);
                self.address.set(text);
                self.is_address_edited = true;
                self.suggest(false);
            }
            (Action::SetTextSelection, Some(ActionData::SetTextSelection(selection)))
                if is_address(spot) =>
            {
                if !self.is_address_focused {
                    self.focus_address(true);
                }
                select(&mut self.address, selection);
            }
            _ => return false,
        }
        true
    }

    /// Does something with a row of a list or a menu.
    fn act_on_row(&mut self, panel: Panel, index: usize, action: Action) -> bool {
        let is_press = matches!(action, Action::Click | Action::Expand);
        if !is_press && action != Action::Focus && action != Action::ScrollIntoView {
            return false;
        }
        match panel {
            Panel::Menu(level) => {
                if !self
                    .menus
                    .get_mut(level)
                    .is_some_and(|menu| menu.choose(index))
                {
                    return false;
                }
                self.menus.truncate(level + 1);
                if is_press && !self.open_chosen_folder(level) {
                    let choice = self.menus[level].chosen().cloned();
                    self.leave_button();
                    if let Some(choice) = choice {
                        self.choose(choice, false);
                    }
                }
                // The first one of a menu that has opened has the focus.
                if is_press && !self.menus.is_empty() {
                    self.choose_first();
                }
            }
            Panel::Suggestions if is_press => _ = self.open_suggestion(index, false, true),
            Panel::Overlay if is_press => self.use_overlay(|overlay| overlay.choose(index)),
            _ => return false,
        }
        self.window.request_redraw();
        true
    }

    fn act_on_part(&mut self, panel: Panel, part: &Part, request: &ActionRequest) -> bool {
        let spot = Spot::Part(panel, part.id);
        match (request.action, &request.data) {
            (Action::Focus, _) if part.is_stop() => self.focus_on(spot),
            (Action::Click, _) if part.is_field() => self.focus_on(spot),
            (Action::Click | Action::Expand, _) if part.is_stop() => {
                self.press_part(panel, part, MouseButton::Left);
            }
            (Action::ShowContextMenu, _) if panel == Panel::Start => {
                self.press_part(panel, part, MouseButton::Right);
            }
            (Action::Increment | Action::Decrement, _) if is_slider(&part.kind) => {
                let step = if request.action == Action::Increment {
                    5.0
                } else {
                    -5.0
                };
                self.use_overlay(|overlay| {
                    overlay.nudge(part.id, step, 0.0);
                    Outcome::Stays
                });
            }
            (Action::SetValue, Some(ActionData::Value(text))) if part.is_field() => {
                self.focus_on(spot);
                match panel {
                    // It looks for the text at once.
                    Panel::Find => {
                        if let Some(bar) = &mut self.find_bar {
                            bar.field.select_all();
                        }
                        self.find_text(text);
                    }
                    panel => {
                        let Some(field) = self.field_of(panel) else {
                            return false;
                        };
                        field.select_all();
                        field.insert(text);
                        self.changed_field(panel);
                    }
                }
            }
            (Action::SetTextSelection, Some(ActionData::SetTextSelection(selection)))
                if part.is_field() =>
            {
                self.focus_on(spot);
                let Some(field) = self.field_of(panel) else {
                    return false;
                };
                select(field, selection);
                self.changed_field(panel);
            }
            _ => return false,
        }
        true
    }

    /// The text box of a panel that has the keys.
    fn field_of(&mut self, panel: Panel) -> Option<&mut TextField> {
        match panel {
            Panel::Find => self.find_bar.as_mut().map(|bar| &mut bar.field),
            Panel::Editor => self.editor.as_mut().map(|editor| editor.field()),
            Panel::Password => self.password_window().map(|window| window.field()),
            Panel::Passkey => self.passkey_window()?.field(),
            Panel::Printing => self
                .printing
                .as_mut()
                .map(|printing| &mut printing.window.pages),
            Panel::Overlay => overlay(&mut self.overlays, &self.tabs)?.field(),
            Panel::DevTools => self.devtools.as_mut().map(|devtools| devtools.field()),
            Panel::Start => self.start_page.as_mut().map(|page| &mut page.field),
            _ => None,
        }
    }

    fn changed_field(&mut self, panel: Panel) {
        match panel {
            Panel::Find => {
                if let Some(bar) = &mut self.find_bar {
                    bar.changed();
                }
            }
            Panel::Printing => {
                if let Some(printing) = &mut self.printing {
                    printing.window.changed();
                }
            }
            Panel::Overlay => {
                if let Some(overlay) = overlay(&mut self.overlays, &self.tabs) {
                    overlay.typed();
                }
            }
            Panel::Start => {
                if let Some(page) = &mut self.start_page {
                    page.typed(true);
                }
            }
            _ => {}
        }
        self.window.request_redraw();
    }

    // The bars

    fn tab_items(&self) -> Item {
        let views = self.tabs.views();
        let count = views.len();
        let active = self.tabs.active_index();
        let is_on_side = self.side.is_some();
        let mut tabs = Vec::new();
        for (index, view) in views.iter().enumerate() {
            let Some(tab) = self.tabs.id_at(index) else {
                continue;
            };
            let mut node = Node::new(Role::Tab);
            node.set_label(view.title.as_str());
            node.set_selected(index == active);
            // It counts from nought, and the list says how many there are.
            node.set_position_in_set(index);
            let states = [
                (view.is_pinned, "pinned"),
                (view.is_loading, "loading"),
                (view.has_news, "has news"),
            ];
            let group = (view.group.as_ref()).map(|group| format!("in group {}", group.title));
            let states: Vec<_> = states
                .into_iter()
                .filter(|(is_so, _)| *is_so)
                .map(|(_, state)| state)
                .chain(group.as_deref())
                .collect();
            if !states.is_empty() {
                node.set_state_description(states.join(", "));
            }
            for action in [Action::Click, Action::Focus, Action::ShowContextMenu] {
                node.add_action(action);
            }
            // The others are scrolled away, but can still be read and gone to.
            if let Some(place) = self.place_of_target(Target::Tab(index)) {
                node.set_bounds(bounds(place));
            }
            let close = self.place_of_target(Target::CloseTab(index)).map(|place| {
                let mut node = button("Close tab", place);
                node.remove_action(Action::Focus);
                item(Key::CloseTab(tab), node)
            });
            tabs.push(Item {
                key: Key::Spot(Spot::Tab(tab)),
                node,
                children: close.into_iter().collect(),
            });
        }
        let others = [
            (Target::SideToggle, "Fold the list of tabs"),
            (Target::NewTab, "New tab"),
        ];
        for (target, name) in others {
            if let Some(place) = self.place_of_target(target) {
                tabs.push(item(Key::Spot(Spot::Bar(target)), button(name, place)));
            }
        }
        let mut node = Node::new(Role::TabList);
        node.set_label("Tabs");
        node.set_size_of_set(count);
        node.set_orientation(match is_on_side {
            true => Orientation::Vertical,
            false => Orientation::Horizontal,
        });
        with_children(Key::Tabs, node, tabs)
    }

    fn toolbar_items(&self) -> Item {
        let targets = self.with_view(|view, _| view.toolbar());
        let mut buttons = Vec::new();
        // Those that can do nothing now are there all the same.
        for (target, name) in [(Target::Back, "Back"), (Target::Forward, "Forward")] {
            if let Some(place) = self
                .place_of_target(target)
                .filter(|_| !targets.contains(&target))
            {
                let mut node = button(name, place);
                node.clear_actions();
                node.set_disabled();
                buttons.push(item(Key::Spot(Spot::Bar(target)), node));
            }
        }
        for target in targets {
            let Some(place) = self.place_of_target(target) else {
                continue;
            };
            let key = Key::Spot(Spot::Bar(target));
            if target == Target::Address {
                buttons.push(self.address_item(place));
                continue;
            }
            let mut node = button(&self.name_of(target), place);
            self.describe(target, &mut node);
            buttons.push(item(key, node));
        }
        // In the order on the screen.
        let left = |item: &Item| item.node.bounds().map_or(0.0, |bounds| bounds.x0);
        buttons.sort_by(|one, other| left(one).total_cmp(&left(other)));
        let mut node = Node::new(Role::Toolbar);
        node.set_label("Toolbar");
        with_children(Key::Toolbar, node, buttons)
    }

    fn address_item(&self, place: Rect) -> Item {
        let spot = Spot::Bar(Target::Address);
        let mut node = Node::new(Role::EditableComboBox);
        node.set_label("Address and search");
        node.set_placeholder("Search or type an address");
        node.set_has_popup(HasPopup::Listbox);
        node.set_expanded(self.suggestions.is_some());
        node.add_action(Action::ShowContextMenu);
        node.set_bounds(bounds(place));
        text_box(
            spot,
            node,
            &self.address.shown().text().to_owned(),
            self.address.selected_from_to(),
        )
    }

    fn name_of(&self, target: Target) -> String {
        match target {
            Target::Back => "Back".into(),
            Target::Forward => "Forward".into(),
            Target::Reload => {
                let views = self.tabs.views();
                let can_stop = views
                    .get(self.tabs.active_index())
                    .is_some_and(|tab| tab.can_stop);
                if can_stop {
                    "Stop".into()
                } else {
                    "Reload".into()
                }
            }
            Target::Shield => shield_name(&self.shield_view()),
            Target::Site => match self.site_view() {
                Some(view) if view.is_located => "Site permissions, location in use".into(),
                _ => "Site permissions".into(),
            },
            Target::Update => match self.update_view() {
                Some(update) => update.label().0.into(),
                None => "Update".into(),
            },
            Target::Focus => self.focus_view().map_or_else(String::new, crate::strip::FocusView::label),
            Target::Downloads => "Downloads".into(),
            Target::Capture => {
                let sign = self.capturing.sign.as_ref();
                sign.map_or_else(String::new, |sign| sign.text().to_owned())
            }
            Target::StopCapture => "Stop camera, microphone and screen sharing".into(),
            Target::Extension(index) => {
                let button = self.buttons.get(index);
                button.map_or_else(String::new, |button| button.title.clone())
            }
            Target::Profile => match super::switching::shown(&self.profiles) {
                Some(about) => format!("Profile: {}", about.name),
                None => "Profile".into(),
            },
            Target::Menu => "Main menu".into(),
            Target::Star if self.is_bookmarked == Some(true) => "Edit bookmark".into(),
            Target::Star => "Bookmark this page".into(),
            Target::Film => "Small video window".into(),
            Target::Map => "Walk in this map".into(),
            Target::Reader => "Read Mode".into(),
            Target::Bookmark(index) => {
                let bookmark = self.bookmarks_view.items.get(index);
                match bookmark.map(|bookmark| bookmark.name()) {
                    // Some have only their icon.
                    Some("") | None => "Bookmark without a name".into(),
                    Some(name) => name.into(),
                }
            }
            Target::MoreBookmarks => "More bookmarks".into(),
            Target::OtherBookmarks => match &self.bookmarks_view.other {
                Some(folder) => folder.name().into(),
                None => "Other bookmarks".into(),
            },
            Target::BookmarksBar => "Import bookmarks".into(),
            _ => String::new(),
        }
    }

    /// Adds what a button has besides its name.
    fn describe(&self, target: Target, node: &mut Node) {
        let is_folder = match target {
            Target::Menu
            | Target::Profile
            | Target::Shield
            | Target::Site
            | Target::Update
            | Target::Focus
            | Target::MoreBookmarks
            | Target::OtherBookmarks => true,
            Target::Bookmark(index) => {
                let bookmark = self.bookmarks_view.items.get(index);
                bookmark.is_some_and(|bookmark| bookmark.is_folder)
            }
            _ => false,
        };
        if is_folder {
            node.set_has_popup(HasPopup::Menu);
            node.set_expanded(!self.menus.is_empty() && self.panel_from == Some(target));
        }
        match target {
            Target::Star => node.set_toggled(Toggled::from(self.is_bookmarked == Some(true))),
            Target::Film => node.set_toggled(Toggled::from(self.tabs.film() == Some(true))),
            Target::Reader => node.set_toggled(Toggled::from(self.tabs.reader() == Some(true))),
            Target::Extension(index) => {
                node.add_action(Action::ShowContextMenu);
                if let Some(button) = self.buttons.get(index) {
                    if !button.badge.is_empty() {
                        node.set_state_description(button.badge.as_str());
                    }
                    if !button.is_enabled {
                        node.set_description("Not on this page");
                    }
                }
            }
            Target::Downloads => {
                node.set_expanded(self.download_list.is_some());
                if let Some(downloads) = self.downloads_view.filter(|view| view.is_running) {
                    node.set_state_description(match downloads.progress {
                        Some(part) => format!("{:.0}%", part * 100.0),
                        None => "running".into(),
                    });
                }
            }
            Target::Bookmark(_) | Target::OtherBookmarks | Target::BookmarksBar => {
                node.add_action(Action::ShowContextMenu);
            }
            _ => {}
        }
    }

    fn bookmark_items(&self) -> Option<Item> {
        let spots = self.bookmark_spots().into_iter();
        let buttons: Vec<_> = spots
            .filter_map(|spot| {
                let Spot::Bar(target) = spot else { return None };
                let mut node = button(&self.name_of(target), self.place_of(spot)?);
                self.describe(target, &mut node);
                Some(item(Key::Spot(spot), node))
            })
            .collect();
        if buttons.is_empty() {
            return None;
        }
        let mut node = Node::new(Role::Toolbar);
        node.set_label("Bookmarks");
        Some(with_children(Key::Bookmarks, node, buttons))
    }

    fn frame_items(&self) -> Option<Item> {
        let maximize = if self.window.is_maximized() {
            "Restore"
        } else {
            "Maximize"
        };
        let all = [
            (Target::Minimize, "Minimize"),
            (Target::Maximize, maximize),
            (Target::CloseWindow, "Close window"),
        ];
        let buttons: Vec<_> = all
            .into_iter()
            .filter_map(|(target, name)| {
                debug_assert!(is_window_button(target));
                let mut node = button(name, self.place_of_target(target)?);
                // Every system has its own keys for these.
                node.remove_action(Action::Focus);
                Some(item(Key::FrameButton(target), node))
            })
            .collect();
        let mut node = Node::new(Role::Group);
        node.set_label("Window");
        (!buttons.is_empty()).then(|| with_children(Key::Frame, node, buttons))
    }

    // What is over the page or in its place

    fn notes(&self) -> Vec<Item> {
        let mut notes = Vec::new();
        let is_empty = self.tabs.page().is_none() && self.tabs.url().is_none();
        let private = self.private_note.as_ref().filter(|_| is_empty);
        let sandbox = self
            .sandbox_note
            .as_ref()
            .filter(|_| self.tabs.no_sandbox().is_some());
        let all = [
            (Key::PrivateNote, private, Role::Note, Live::Polite),
            (Key::SandboxNote, sandbox, Role::Alert, Live::Assertive),
        ];
        for (key, note, role, live) in all {
            if let Some(note) = note {
                let mut node = Node::new(role);
                node.set_label(note.heading());
                node.set_value(note.lines().join(" "));
                node.set_live(live);
                node.set_bounds(bounds(note.area()));
                notes.push(item(key, node));
            }
        }
        if let Some(site) = self.tabs.fills_screen() {
            let mut node = Node::new(Role::Alert);
            node.set_label(full_screen_note::text(&site));
            node.set_live(Live::Assertive);
            notes.push(item(Key::FullScreenNote, node));
        }
        notes
    }

    fn panel_item(&self, panel: Panel) -> Option<Item> {
        let parts = self.parts(panel);
        if parts.is_empty() {
            return None;
        }
        let texts = || {
            let texts = parts.iter().filter(|part| part.kind == Kind::Text);
            let texts: Vec<_> = texts.map(|part| part.name.as_str()).collect();
            texts.join(" ")
        };
        let mut place = parts
            .iter()
            .map(|part| part.place)
            .reduce(|one, other| one.union(other))?;
        let mut role = Role::Dialog;
        let name: String;
        let (mut is_modal, mut live) = (false, None);
        match panel {
            Panel::Menu(level) => {
                role = Role::Menu;
                name = "Menu".into();
                place = self.menus.get(level)?.area();
            }
            Panel::Suggestions => {
                role = Role::ListBox;
                name = "Suggestions".into();
                place = self.suggestions.as_ref()?.area();
            }
            Panel::Downloads => {
                name = "Downloads".into();
                place = self.download_list.as_ref()?.area();
            }
            Panel::Notice => {
                role = Role::Alert;
                name = texts();
                place = self.notice.as_ref()?.area();
                // Pop-ups that were blocked can wait for the end of a sentence.
                live = Some(match self.pop_up_notice {
                    Some(_) => Live::Polite,
                    None => Live::Assertive,
                });
            }
            Panel::Reading => {
                let (shown, bar, _) = self.shown_reading_bar()?;
                role = Role::Group;
                name = "Listen Mode".into();
                place = bar.area();
                live = shown.is_news.then_some(Live::Polite);
            }
            Panel::Notices => {
                role = Role::Group;
                name = "Notifications".into();
                live = Some(Live::Polite);
            }
            Panel::Find => {
                role = Role::Search;
                name = "Find in page".into();
            }
            Panel::Editor => {
                let editor = self.editor.as_ref()?;
                name = editor.heading().into();
                place = editor.area();
            }
            Panel::Password => {
                name = "Sign in".into();
                place = self.password_windows[self.shown_password_window()?].area();
                is_modal = true;
            }
            Panel::Passkey => {
                let window = self.shown_passkey_window()?;
                name = window.title().into();
                place = window.area();
                is_modal = true;
            }
            Panel::Import => {
                name = "Import from another browser".into();
                place = self.import.as_ref()?.area();
                is_modal = true;
            }
            Panel::Printing => {
                name = "Print".into();
                place = self.printing.as_ref()?.window.whole_area();
                is_modal = true;
            }
            Panel::Overlay => {
                let overlay = self.shown_overlay()?;
                place = overlay.area();
                (role, name) = if overlay.is_dialog() {
                    is_modal = true;
                    (Role::AlertDialog, texts())
                } else if overlay.is_color() {
                    (Role::Dialog, "Choose a color".into())
                } else if overlay.is_select() {
                    (Role::ListBox, "Choices".into())
                } else {
                    (Role::Menu, "Menu".into())
                };
            }
            Panel::Start => {
                role = Role::Group;
                name = "Start page".into();
            }
            Panel::DevTools => {
                role = Role::Pane;
                name = "Developer tools".into();
            }
        }
        let mut node = Node::new(role);
        node.set_label(name);
        node.set_bounds(bounds(place));
        if is_modal {
            node.set_modal();
        }
        if let Some(live) = live {
            node.set_live(live);
        }
        let count = parts.iter().filter(|part| is_row(&part.kind)).count();
        if count > 0 {
            node.set_size_of_set(count);
        }
        let mut row = 0;
        let mut children = Vec::new();
        for part in &parts {
            let mut child = part_item(panel, role, part);
            if is_row(&part.kind) {
                child.node.set_position_in_set(row);
                row += 1;
            }
            children.push(child);
        }
        if panel == Panel::DevTools {
            let mut log = Node::new(Role::Log);
            log.set_label("Output");
            log.set_value(self.devtools_lines().join("\n"));
            log.set_live(Live::Polite);
            children.push(item(Key::Log, log));
        }
        Some(Item {
            key: Key::Panel(panel),
            node,
            children,
        })
    }
}

fn part_item(panel: Panel, list: Role, part: &Part) -> Item {
    let spot = Spot::Part(panel, part.id);
    let mut node = Node::new(match (&part.kind, list) {
        (Kind::Text, _) if panel == Panel::Find => Role::Status,
        // One of the developer tools.
        (Kind::Text, _) if panel == Panel::DevTools && part.id == 0 => Role::Group,
        (Kind::Text, _) => Role::Label,
        (Kind::Button, _) => Role::Button,
        (Kind::Check(_), _) => Role::CheckBox,
        (Kind::Radio(_), _) => Role::RadioButton,
        (Kind::List, _) => Role::ComboBox,
        (
            Kind::Field {
                is_secret: true, ..
            },
            _,
        ) => Role::PasswordInput,
        (Kind::Field { .. }, _) => Role::TextInput,
        (Kind::Slider(_), _) => Role::Slider,
        (Kind::Progress(_), _) => Role::ProgressIndicator,
        (Kind::Row(_), Role::ListBox) => Role::ListBoxOption,
        (Kind::Row(state), _) if state.is_checked.is_some() => Role::MenuItemCheckBox,
        (Kind::Row(_), _) => Role::MenuItem,
    });
    node.set_bounds(bounds(part.place));
    match node.role() {
        // What it says is its value. Its name would be left out.
        Role::Label => node.set_value(part.name.as_str()),
        _ => node.set_label(part.name.as_str()),
    }
    if !part.is_enabled {
        node.set_disabled();
    }
    if let Kind::Field { selection, .. } = part.kind {
        return text_box(spot, node, &part.value, selection);
    }
    if part.is_stop() {
        node.add_action(Action::Click);
        node.add_action(Action::Focus);
    }
    match &part.kind {
        Kind::Text if panel == Panel::Find => node.set_live(Live::Polite),
        Kind::Check(is_on) | Kind::Radio(is_on) => node.set_toggled(Toggled::from(*is_on)),
        Kind::List => node.set_has_popup(HasPopup::Menu),
        Kind::Slider(_) => {
            node.add_action(Action::Increment);
            node.add_action(Action::Decrement);
        }
        Kind::Row(state) => {
            if part.is_enabled {
                node.add_action(Action::Click);
                node.add_action(Action::Focus);
            }
            if list == Role::ListBox {
                node.set_selected(state.is_chosen || state.is_checked == Some(true));
            } else if let Some(is_checked) = state.is_checked {
                node.set_toggled(Toggled::from(is_checked));
            }
            if let Some(is_open) = state.is_open {
                node.set_has_popup(HasPopup::Menu);
                node.set_expanded(is_open);
            }
        }
        _ => {}
    }
    if let Kind::Slider(value) | Kind::Progress(Some(value)) = part.kind {
        node.set_min_numeric_value(0.0);
        node.set_max_numeric_value(100.0);
        node.set_numeric_value((value * 100.0).round());
    }
    if !part.value.is_empty() && part.value != part.name {
        match (&part.kind, panel) {
            // These are the keys that do the same.
            (Kind::Row(_), Panel::Menu(_)) => node.set_keyboard_shortcut(part.value.as_str()),
            (Kind::List, _) => node.set_value(part.value.as_str()),
            _ => node.set_description(part.value.as_str()),
        }
    }
    if panel == Panel::Start && part.is_stop() {
        node.add_action(Action::ShowContextMenu);
    }
    item(Key::Spot(spot), node)
}

/// A text box with the letters in it. The selection is in bytes, with the cursor at its second.
fn text_box(spot: Spot, mut node: Node, text: &str, (from, to): (usize, usize)) -> Item {
    let mut letters = Node::new(Role::TextRun);
    letters.set_value(text);
    letters.set_text_direction(TextDirection::LeftToRight);
    // No character has more than four bytes.
    let lengths: Vec<u8> = text.chars().map(|letter| letter.len_utf8() as u8).collect();
    letters.set_character_lengths(lengths);
    letters.set_word_starts(word_starts(text));
    if let Some(place) = node.bounds() {
        letters.set_bounds(place);
    }
    let position = |end: usize| TextPosition {
        node: LETTERS,
        character_index: text.get(..end).unwrap_or(text).chars().count(),
    };
    node.set_value(text);
    node.set_text_selection(TextSelection {
        anchor: position(from),
        focus: position(to),
    });
    for action in [
        Action::Click,
        Action::Focus,
        Action::SetValue,
        Action::SetTextSelection,
    ] {
        node.add_action(action);
    }
    Item {
        key: Key::Spot(spot),
        node,
        children: vec![item(Key::Letters(spot), letters)],
    }
}

/// By characters. Those past the first 255 cannot be told.
fn word_starts(text: &str) -> Vec<u8> {
    let mut starts = Vec::new();
    let mut was_letter = false;
    for (index, letter) in text.chars().enumerate() {
        let Ok(index) = u8::try_from(index) else {
            break;
        };
        let is_letter = letter.is_alphanumeric();
        if is_letter && !was_letter {
            starts.push(index);
        }
        was_letter = is_letter;
    }
    starts
}

fn select(field: &mut TextField, selection: &TextSelection) {
    field.select(
        selection.anchor.character_index,
        selection.focus.character_index,
    );
}

fn shield_name(shield: &crate::strip::ShieldView) -> String {
    let count = |count: usize, one: &str, more: &str| match count {
        0 => String::new(),
        1 => format!(", 1 {one} blocked"),
        count => format!(", {count} {more} blocked"),
    };
    let state = match shield.is_on {
        true => count(shield.blocked, "request", "requests"),
        false => ", off on this page".into(),
    };
    format!(
        "Ad blocker{state}{}",
        count(shield.pop_ups, "pop-up", "pop-ups")
    )
}

fn button(name: &str, place: Rect) -> Node {
    let mut node = Node::new(Role::Button);
    node.set_label(name);
    node.set_bounds(bounds(place));
    node.add_action(Action::Click);
    node.add_action(Action::Focus);
    node
}

fn item(key: Key, node: Node) -> Item {
    Item {
        key,
        node,
        children: Vec::new(),
    }
}

/// Something as large as everything in it.
fn with_children(key: Key, mut node: Node, children: Vec<Item>) -> Item {
    let places = children.iter().filter_map(|child| child.node.bounds());
    if let Some(place) = places.reduce(|one, other| one.union(other)) {
        node.set_bounds(place);
    }
    Item {
        key,
        node,
        children,
    }
}

fn bounds(place: Rect) -> Bounds {
    Bounds::new(place.x0, place.y0, place.x1, place.y1)
}

fn is_address(spot: Spot) -> bool {
    spot == Spot::Bar(Target::Address)
}

fn is_row(kind: &Kind) -> bool {
    matches!(kind, Kind::Row(_))
}

fn is_chosen(kind: &Kind) -> bool {
    matches!(kind, Kind::Row(state) if state.is_chosen)
}

fn is_slider(kind: &Kind) -> bool {
    matches!(kind, Kind::Slider(_))
}

#[cfg(test)]
mod tests {
    use vello_cpu::kurbo::Point;

    use super::*;
    use crate::parts::RowState;
    use crate::strip::ShieldView;

    fn part(kind: Kind) -> Part {
        Part::new(
            3,
            kind,
            "Name",
            Rect::new(1.0, 2.0, 11.0, 12.0),
            Point::new(100.0, 0.0),
            2.0,
        )
    }

    #[test]
    fn text_boxes_have_their_letters() {
        let place = Rect::new(0.0, 0.0, 10.0, 10.0);
        let mut field = TextField::default();
        field.set("grüße an");
        field.select(2, 5);
        let part = Part::field(0, "Name", &field, place, Point::ZERO, 1.0);
        let found = part_item(Panel::Editor, Role::Dialog, &part);
        assert_eq!(found.node.role(), Role::TextInput);
        assert_eq!(found.node.value(), Some("grüße an"));
        let selection = found.node.text_selection().unwrap();
        assert_eq!(selection.anchor.character_index, 2);
        assert_eq!(selection.focus.character_index, 5);
        let letters = &found.children[0];
        assert_eq!(letters.key, Key::Letters(Spot::Part(Panel::Editor, 0)));
        assert_eq!(letters.node.character_lengths(), [1, 1, 2, 2, 1, 1, 1, 1]);
        assert_eq!(letters.node.word_starts(), [0, 6]);
    }

    #[test]
    fn passwords_stay_secret() {
        let place = Rect::new(0.0, 0.0, 10.0, 10.0);
        let mut field = TextField::secret();
        field.insert("geheim");
        let part = Part::field(1, "Password", &field, place, Point::ZERO, 1.0);
        let found = part_item(Panel::Password, Role::Dialog, &part);
        assert_eq!(found.node.role(), Role::PasswordInput);
        assert_eq!(found.node.value(), Some("••••••"));
        assert_eq!(found.children[0].node.value(), Some("••••••"));
        assert_eq!(
            found.node.text_selection().unwrap().focus.character_index,
            6
        );
    }

    #[test]
    fn long_addresses() {
        assert_eq!(word_starts(&"ab ".repeat(200)).last(), Some(&255));
    }

    #[test]
    fn rows_say_what_they_are() {
        let state = RowState {
            is_chosen: true,
            is_checked: Some(true),
            is_open: None,
        };
        let row = part(Kind::Row(state));
        let in_menu = part_item(Panel::Menu(0), Role::Menu, &row).node;
        assert_eq!(in_menu.role(), Role::MenuItemCheckBox);
        assert_eq!(in_menu.toggled(), Some(Toggled::True));
        assert!(in_menu.supports_action(Action::Click));
        assert_eq!(in_menu.bounds(), Some(Bounds::new(102.0, 4.0, 122.0, 24.0)));
        let in_list = part_item(Panel::Overlay, Role::ListBox, &row).node;
        assert_eq!(in_list.role(), Role::ListBoxOption);
        assert_eq!(in_list.is_selected(), Some(true));
        let state = RowState {
            is_open: Some(false),
            ..RowState::default()
        };
        let folder = part_item(Panel::Menu(0), Role::Menu, &part(Kind::Row(state))).node;
        assert_eq!(folder.is_expanded(), Some(false));
        let off = part_item(Panel::Menu(0), Role::Menu, &row.enabled(false)).node;
        assert!(off.is_disabled() && !off.supports_action(Action::Click));
    }

    #[test]
    fn numbers() {
        let node = part_item(
            Panel::Downloads,
            Role::Dialog,
            &part(Kind::Progress(Some(0.254))),
        )
        .node;
        assert_eq!(node.role(), Role::ProgressIndicator);
        assert_eq!(node.numeric_value(), Some(25.0));
        let node = part_item(Panel::Downloads, Role::Dialog, &part(Kind::Progress(None))).node;
        assert_eq!(node.numeric_value(), None);
        assert!(!node.supports_action(Action::Focus));
    }

    #[test]
    fn the_shield_has_its_count() {
        let shield = |is_on, blocked, pop_ups| {
            shield_name(&ShieldView {
                is_on,
                blocked,
                pop_ups,
            })
        };
        assert_eq!(shield(true, 0, 0), "Ad blocker");
        assert_eq!(
            shield(true, 1, 2),
            "Ad blocker, 1 request blocked, 2 pop-ups blocked"
        );
        assert_eq!(shield(false, 9, 0), "Ad blocker, off on this page");
    }

    #[test]
    fn texts_are_read() {
        let place = Rect::ZERO;
        let text = Part::new(10, Kind::Text, "Leave this page?", place, Default::default(), 1.0);
        let item = part_item(Panel::Overlay, Role::AlertDialog, &text);
        assert_eq!(item.node.role(), Role::Label);
        assert_eq!(item.node.value(), Some("Leave this page?"));
    }
}
