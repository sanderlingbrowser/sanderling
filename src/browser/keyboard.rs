//! Using the browser's own interface without a mouse: which part of it the keys go to, and what
//! they do there. It works as in Chromium. F6 goes from one area of the window to the next, Tab from
//! one button to the next, Enter and the space bar press it, and Escape goes back to the page.

use std::time::{Duration, Instant};

use servo::{DevicePoint, InputEvent};
use vello_cpu::kurbo::{Point, Rect};
use winit::event::{ElementState, KeyEvent, MouseButton};
use winit::keyboard::{Key, ModifiersState, NamedKey};

use super::{Browser, overlay};
use crate::focus_ring;
use crate::keys;
use crate::overlay::Overlay;
use crate::parts::{Kind, Part, next, towards};
use crate::print_window;
use crate::strip::{self, Target};
use crate::tabs::TabId;

/// Alt that is held for longer is for the page or for the mouse.
const SHORT_PRESS: Duration = Duration::from_millis(500);
const IS_MAC: bool = cfg!(target_os = "macos");

/// A list or a small window over the page, or beside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Panel {
    /// By how many others are open below it.
    Menu(usize),
    Suggestions,
    Downloads,
    Notice,
    /// The bar while something is read aloud.
    Reading,
    Notices,
    Find,
    Editor,
    Password,
    Passkey,
    Import,
    Printing,
    /// What the page has asked for.
    Overlay,
    Start,
    DevTools,
}

/// What the keys go to if that is not a text box, a page or a list by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Spot {
    Tab(TabId),
    /// Never a tab, whose number can change.
    Bar(Target),
    /// By the number that the panel has given it.
    Part(Panel, usize),
}

/// What F6 goes through, in this order.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Area {
    Address,
    Tabs,
    Bookmarks,
    Page,
    SidePanel,
    Panel(Panel),
}

impl Browser {
    // What is where

    fn tab_spots(&self) -> Vec<Spot> {
        let has_side = self.side.is_some();
        let toggle = has_side.then_some(Spot::Bar(Target::SideToggle));
        let tabs = (0..self.tabs.count()).filter_map(|index| self.tabs.id_at(index));
        let new_tab = Spot::Bar(Target::NewTab);
        toggle.into_iter().chain(tabs.map(Spot::Tab)).chain([new_tab]).collect()
    }

    pub(super) fn bookmark_spots(&self) -> Vec<Spot> {
        if self.bookmarks.is_none() || !self.tabs.shows_bookmarks.get() {
            return Vec::new();
        }
        let targets = self.with_view(|view, _| view.bookmark_targets());
        if targets.is_empty() && self.has_no_bookmarks() && self.data.is_some() {
            // It says that a click there imports some.
            return vec![Spot::Bar(Target::BookmarksBar)];
        }
        targets.into_iter().map(Spot::Bar).collect()
    }

    fn toolbar_spots(&self) -> Vec<Spot> {
        let targets = self.with_view(|view, _| view.toolbar());
        targets.into_iter().map(Spot::Bar).collect()
    }

    /// Whether the strip is there at all.
    fn has_strip(&self) -> bool {
        self.tabs.strip_height() > 0
    }

    /// Everything around the page in the order of the Tab key, in groups for the arrow keys.
    fn spots(&self) -> [Vec<Spot>; 3] {
        if !self.has_strip() {
            return Default::default();
        }
        let (tabs, toolbar, bookmarks) =
            (self.tab_spots(), self.toolbar_spots(), self.bookmark_spots());
        match self.side {
            Some(_) => [toolbar, bookmarks, tabs],
            None => [tabs, toolbar, bookmarks],
        }
    }

    /// Where something is on the window, in pixels of the screen. None if it does not show.
    pub(super) fn place_of(&self, spot: Spot) -> Option<Rect> {
        let target = match spot {
            Spot::Tab(tab) => Target::Tab(self.tabs.index_of(tab)?),
            Spot::Bar(target) => target,
            Spot::Part(panel, id) => {
                let parts = self.parts(panel).into_iter();
                return parts.filter(|part| part.id == id).map(|part| part.place).next();
            }
        };
        self.place_of_target(target)
    }

    pub(super) fn place_of_target(&self, target: Target) -> Option<Rect> {
        if !self.has_strip() {
            return None;
        }
        let scale = self.window.scale_factor();
        let is_on_side = match target {
            Target::Tab(_) | Target::CloseTab(_) | Target::NewTab => self.side.is_some(),
            target => target == Target::SideToggle,
        };
        if is_on_side {
            let place = self.side.as_ref()?.area(target)?;
            let top = f64::from(self.tabs.strip_height());
            return Some(strip::scaled(place, scale) + Point::new(0.0, top).to_vec2());
        }
        let place = self.with_view(|view, _| view.area(target))?;
        Some(strip::scaled(place, scale))
    }

    pub(super) fn shown_overlay(&self) -> Option<&Overlay> {
        super::top_overlay(&self.overlays, &self.tabs).map(|index| &self.overlays[index])
    }

    /// What a panel has in it. Nothing if it is not open.
    pub(super) fn parts(&self, panel: Panel) -> Vec<Part> {
        let is_fullscreen = self.tabs.is_fullscreen.get();
        let parts = match panel {
            Panel::Menu(level) => self.menus.get(level).map(|menu| menu.parts()),
            Panel::Suggestions => self.suggestions.as_ref().map(|list| list.parts()),
            Panel::Downloads => self.download_list.as_ref().map(|list| list.parts()),
            Panel::Notice if is_fullscreen => None,
            Panel::Notice => self.notice.as_ref().map(|notice| notice.parts()),
            Panel::Reading => self.shown_reading_bar().map(|(_, bar, _)| bar.parts()),
            Panel::Notices => Some(self.notices.parts()),
            Panel::Find => self.find_bar.as_ref().map(|bar| bar.parts()),
            Panel::Editor => self.editor.as_ref().map(|editor| editor.pieces()),
            Panel::Password => {
                let window = self.shown_password_window();
                window.map(|index| self.password_windows[index].parts())
            }
            Panel::Passkey => self.shown_passkey_window().map(|window| window.parts()),
            Panel::Import if is_fullscreen => None,
            Panel::Import => self.import.as_ref().map(|dialog| dialog.parts()),
            Panel::Printing => self.printing.as_ref().map(|printing| printing.window.pieces()),
            Panel::Overlay => self.shown_overlay().map(|overlay| overlay.parts()),
            Panel::Start => self.start_page.as_ref().map(|page| page.parts()),
            Panel::DevTools => Some(self.devtools_parts()),
        };
        parts.unwrap_or_default()
    }

    /// The window whose parts the Tab key goes through now.
    pub(super) fn key_panel(&self) -> Option<Panel> {
        if !self.menus.is_empty() || self.popup.is_some() {
            return None;
        }
        match self.focus {
            Some(Spot::Part(panel, _)) => return Some(panel),
            _ if self.editor.is_some() => return Some(Panel::Editor),
            None if !self.is_address_focused => {}
            _ => return None,
        }
        if self.import.is_some() {
            return Some(Panel::Import);
        }
        if self.printing.is_some() {
            return Some(Panel::Printing);
        }
        if let Some(overlay) = self.shown_overlay() {
            return (overlay.is_dialog() || overlay.is_color()).then_some(Panel::Overlay);
        }
        if self.is_finding() {
            return Some(Panel::Find);
        }
        if self.shown_password_window().is_some() {
            return Some(Panel::Password);
        }
        if self.shown_passkey_window().is_some() {
            return Some(Panel::Passkey);
        }
        let is_elsewhere = self.side_panel.is_focused() || self.has_devtools_focus();
        (self.start_page.is_some() && !is_elsewhere).then_some(Panel::Start)
    }

    /// The part of a panel that the keys go to: the one that was chosen, or else its text box or
    /// what Enter presses.
    pub(super) fn part_with_keys(&self, panel: Panel) -> Option<usize> {
        if let Some(Spot::Part(chosen, id)) = self.focus
            && chosen == panel
        {
            return Some(id);
        }
        match panel {
            Panel::Find => Some(0),
            Panel::DevTools => Some(0),
            Panel::Editor => self.editor.as_ref().map(|editor| editor.focused()),
            Panel::Password => {
                let window = self.shown_password_window()?;
                Some(self.password_windows[window].focused())
            }
            Panel::Passkey => self.shown_passkey_window()?.part_with_keys(),
            Panel::Overlay => {
                let overlay = self.shown_overlay()?;
                // Enter alone never lets a page see or hear.
                let has_first = overlay.is_dialog() && !overlay.is_consent();
                overlay.field_id().or(has_first.then_some(0))
            }
            _ => None,
        }
    }

    // Going somewhere

    /// Has the keys go to something of the browser's own.
    pub(super) fn focus_on(&mut self, spot: Spot) {
        if spot == Spot::Bar(Target::Address) {
            return self.focus_address(true);
        }
        let panel = match spot {
            Spot::Part(panel, _) => Some(panel),
            _ => None,
        };
        if self.is_address_focused {
            self.leave_address();
        }
        self.side_panel.set_focused(false);
        match &mut self.devtools {
            Some(devtools) if panel == Some(Panel::DevTools) => devtools.focus(),
            _ => self.blur_dock(),
        }
        if let Some(bar) = &mut self.find_bar {
            bar.is_focused = panel == Some(Panel::Find);
            bar.changed();
        }
        self.focus = Some(spot);
        self.page_input = None;
        // What a page has asked for goes away as soon as the page has lost the focus.
        if panel != Some(Panel::Overlay)
            && let Some(page) = self.tabs.page()
        {
            page.set_focused(false);
        }
        match spot {
            Spot::Part(Panel::Editor, field @ 0..2) => {
                if let Some(editor) = &mut self.editor {
                    editor.focus(field);
                }
            }
            Spot::Part(Panel::Password, field @ 0..2) => {
                if let Some(window) = self.password_window() {
                    window.focus(field);
                }
            }
            Spot::Part(Panel::Printing, id) => {
                if let Some(printing) = &mut self.printing {
                    printing.window.is_typing = id == print_window::PAGES;
                    printing.window.pages.select_all();
                    printing.window.changed();
                }
            }
            Spot::Part(Panel::Overlay, id) => {
                if let Some(overlay) = overlay(&mut self.overlays, &self.tabs) {
                    overlay.reveal(id);
                }
            }
            Spot::Part(Panel::Find, 0) => {
                if let Some(bar) = &mut self.find_bar {
                    bar.field.select_all();
                }
            }
            _ => {}
        }
        if spot == Spot::Part(Panel::DevTools, 0) {
            // It has keys of its own.
            self.focus = None;
        }
        self.update_ime();
        // A tab that did not fit comes into sight.
        self.redraw_strip();
    }

    /// Gives the keys back to the page, or to what is open over it.
    pub(super) fn focus_page(&mut self) {
        if let Some(bar) = &mut self.find_bar {
            bar.is_focused = false;
            bar.changed();
        }
        self.blur_dock();
        self.focus_address(false);
    }

    /// Goes to the first or the last part of a panel.
    pub(super) fn focus_parts(&mut self, panel: Panel, first: bool) {
        let stops = self.stops(panel);
        if let Some(id) = next(&stops, None, first) {
            self.focus_on(Spot::Part(panel, id));
        }
    }

    fn stops(&self, panel: Panel) -> Vec<usize> {
        let parts = self.parts(panel).into_iter();
        // The first part of the developer tools takes the keys even if it is no text box.
        let is_stop = |part: &Part| part.is_stop() || panel == Panel::DevTools && part.id == 0;
        parts.filter(is_stop).map(|part| part.id).collect()
    }

    /// Goes to the main menu button, or back to the page if the keys go there already.
    fn focus_menu_button(&mut self) {
        match self.focus == Some(Spot::Bar(Target::Menu)) {
            true => self.focus_page(),
            false => self.focus_on(Spot::Bar(Target::Menu)),
        }
    }

    /// Finds another place for the keys if what they went to has gone. Call this before they are
    /// used and after anything could have changed.
    pub(super) fn mend_focus(&mut self) {
        let Some(spot) = self.focus else { return };
        let has_place = match spot {
            // Also one that does not fit.
            Spot::Tab(tab) => self.has_strip() && self.tabs.index_of(tab).is_some(),
            Spot::Part(panel, id) => self.stops(panel).contains(&id),
            spot => self.place_of(spot).is_some(),
        };
        if has_place {
            return;
        }
        match spot {
            Spot::Part(panel, _) if !self.stops(panel).is_empty() => self.focus_parts(panel, true),
            Spot::Part(Panel::Downloads, _)
                if self.place_of_target(Target::Downloads).is_some() =>
            {
                self.focus_on(Spot::Bar(Target::Downloads));
            }
            Spot::Part(Panel::DevTools, _) if self.devtools.is_some() => {
                self.focus = None;
            }
            _ => self.focus_page(),
        }
    }

    // Areas

    fn areas(&self) -> Vec<Area> {
        let mut areas = Vec::new();
        if self.has_strip() {
            areas.extend([Area::Address, Area::Tabs]);
            if !self.bookmark_spots().is_empty() {
                areas.push(Area::Bookmarks);
            }
        }
        areas.push(Area::Page);
        if self.tabs.panel_width() > 0 {
            areas.push(Area::SidePanel);
        }
        let panels = [
            Panel::DevTools,
            Panel::Notice,
            Panel::Reading,
            Panel::Find,
            Panel::Downloads,
            Panel::Notices,
        ];
        let open = panels.into_iter().filter(|panel| !self.stops(*panel).is_empty());
        areas.extend(open.map(Area::Panel));
        areas
    }

    fn area_with_keys(&self) -> Area {
        if self.is_address_focused {
            return Area::Address;
        }
        match self.focus {
            Some(Spot::Tab(_) | Spot::Bar(Target::NewTab | Target::SideToggle)) => Area::Tabs,
            Some(Spot::Bar(
                Target::Bookmark(_)
                | Target::MoreBookmarks
                | Target::OtherBookmarks
                | Target::BookmarksBar,
            )) => Area::Bookmarks,
            Some(Spot::Bar(_)) => Area::Address,
            Some(Spot::Part(
                panel @ (Panel::DevTools
                | Panel::Notice
                | Panel::Reading
                | Panel::Find
                | Panel::Downloads
                | Panel::Notices),
                _,
            )) => Area::Panel(panel),
            None if self.is_finding() => Area::Panel(Panel::Find),
            None if self.has_devtools_focus() => Area::Panel(Panel::DevTools),
            None if self.side_panel.is_focused() => Area::SidePanel,
            _ => Area::Page,
        }
    }

    fn focus_area(&mut self, area: Area) {
        match area {
            Area::Address => self.focus_address(true),
            Area::Tabs => {
                if let Some(tab) = self.tabs.id_at(self.tabs.active_index()) {
                    self.focus_on(Spot::Tab(tab));
                }
            }
            Area::Bookmarks => {
                if let Some(first) = self.bookmark_spots().first() {
                    self.focus_on(*first);
                }
            }
            Area::Page => {
                self.focus_page();
                if self.key_panel() == Some(Panel::Start) {
                    self.focus_parts(Panel::Start, true);
                }
            }
            Area::SidePanel => {
                self.focus_page();
                self.focus_panel(true);
            }
            Area::Panel(Panel::DevTools) => {
                self.focus_on(Spot::Part(Panel::DevTools, 0));
            }
            Area::Panel(Panel::Find) => self.open_find_bar(),
            Area::Panel(panel) => self.focus_parts(panel, true),
        }
        self.window.request_redraw();
    }

    /// For F6. Returns whether there was anywhere to go.
    fn next_area(&mut self, forward: bool) -> bool {
        if !self.menus.is_empty() {
            return true;
        }
        if self.popup.is_some() || self.editor.is_some() {
            self.close_popup();
        }
        let areas = self.areas();
        let now = self.area_with_keys();
        if areas == [Area::Page] {
            return false;
        }
        let found = next(&areas, Some(now), forward);
        if let Some(area) = found.or_else(|| next(&areas, None, forward)) {
            self.focus_area(area);
        }
        true
    }

    // The keys

    /// The browser's own keys for its interface. Returns whether this was one.
    pub(super) fn interface_shortcut(&mut self, event: &KeyEvent) -> bool {
        const ALT_SHIFT: ModifiersState = ModifiersState::ALT.union(ModifiersState::SHIFT);
        let (is_plain, is_shift) =
            (self.modifiers.is_empty(), self.modifiers == ModifiersState::SHIFT);
        match &event.logical_key {
            // One menu at a time, and not the window that it belongs to.
            Key::Named(NamedKey::Escape)
                if self.menus.len() > 1 || self.editor.is_some() && !self.menus.is_empty() =>
            {
                self.menus.pop();
                if let Some(menu) = self.menus.last_mut() {
                    menu.opened = None;
                }
                self.window.request_redraw();
                true
            }
            Key::Named(NamedKey::F6) if is_plain || is_shift => self.next_area(!is_shift),
            Key::Named(NamedKey::F10) if is_plain && !IS_MAC && self.has_strip() => {
                self.close_popup();
                self.focus_menu_button();
                true
            }
            // On a Mac these type characters.
            Key::Character(key) if self.modifiers == ALT_SHIFT && !IS_MAC && self.has_strip() => {
                let first = match key.to_lowercase().as_str() {
                    "t" => self.toolbar_spots().first().copied(),
                    "b" => self.bookmark_spots().first().copied(),
                    _ => None,
                };
                let Some(first) = first else { return false };
                self.close_popup();
                self.focus_on(first);
                true
            }
            _ => false,
        }
    }

    /// Notices Alt that is pressed alone, which goes to the menu button once it is up again. Returns
    /// whether it did.
    pub(super) fn watch_alt(&mut self, event: &KeyEvent) -> bool {
        if IS_MAC || event.logical_key != Key::Named(NamedKey::Alt) {
            // Something in between, unless that is an older key that comes up.
            if event.state == ElementState::Pressed {
                self.alt_since = None;
            }
            return false;
        }
        if event.state == ElementState::Pressed {
            let is_alone = self.modifiers.difference(ModifiersState::ALT).is_empty();
            // Games use it, and they fill the screen.
            let is_free = is_alone
                && self.has_strip()
                && self.menus.is_empty()
                && self.popup.is_none()
                && self.editor.is_none()
                && self.pressed.is_none();
            if !event.repeat {
                self.alt_since = is_free.then(Instant::now);
            }
            return false;
        }
        if self.alt_since.take().is_none_or(|since| since.elapsed() > SHORT_PRESS) {
            return false;
        }
        // The page knows that it is down.
        if self.is_page_focused()
            && let Some(page) = self.tabs.page()
        {
            let event = keys::keyboard_event(event, self.modifiers);
            page.notify_input_event(InputEvent::Keyboard(event));
        }
        self.focus_menu_button();
        true
    }

    /// The keys that go through the parts of a window or list and use them. Returns whether this was
    /// one, or otherwise the window has its own use for it.
    pub(super) fn panel_key(&mut self, event: &KeyEvent) -> bool {
        let Some(panel) = self.key_panel() else {
            return false;
        };
        let modifiers = self.modifiers.difference(ModifiersState::SHIFT);
        let shift = self.modifiers.shift_key();
        let is_chosen = matches!(self.focus, Some(Spot::Part(..)));
        let Key::Named(key) = &event.logical_key else {
            // Letters are for text boxes only.
            return is_chosen && modifiers.is_empty() && !self.is_field_chosen();
        };
        if panel == Panel::Start
            && is_chosen
            && self.modifiers == ModifiersState::ALT
            && matches!(key, NamedKey::ArrowUp | NamedKey::ArrowDown)
            && let Some(part) = self.part_with_keys(panel)
        {
            return self.step_task(part, *key == NamedKey::ArrowUp);
        }
        if !modifiers.is_empty() {
            return false;
        }
        let parts = self.parts(panel);
        let stops = self.stops(panel);
        let now = self.part_with_keys(panel);
        if *key == NamedKey::Tab {
            self.step_part(panel, &stops, now, !shift);
            return true;
        }
        let part = parts.iter().find(|part| Some(part.id) == now);
        let Some(part) = part.filter(|part| is_chosen && !part.is_field()) else {
            return false;
        };
        let is_down = matches!(key, NamedKey::ArrowDown | NamedKey::ArrowRight);
        match key {
            NamedKey::Enter | NamedKey::Space => {
                if !event.repeat {
                    self.press_part(panel, part, MouseButton::Left);
                }
            }
            NamedKey::ArrowDown if part.kind == Kind::List => {
                self.press_part(panel, part, MouseButton::Left);
            }
            NamedKey::ArrowLeft
            | NamedKey::ArrowRight
            | NamedKey::ArrowUp
            | NamedKey::ArrowDown => match part.kind {
                Kind::Slider(_) => {
                    let step = if shift { 5.0 } else { 1.0 };
                    let (right, up) = match key {
                        NamedKey::ArrowLeft => (-step, 0.0),
                        NamedKey::ArrowRight => (step, 0.0),
                        NamedKey::ArrowUp => (0.0, step),
                        _ => (0.0, -step),
                    };
                    self.nudge(part.id, right, up);
                }
                // What a page can get to see lies in rows and columns.
                Kind::Radio(_) if panel == Panel::Overlay && self.is_choosing_screen() => {
                    let tiles = parts.iter().filter(|part| matches!(part.kind, Kind::Radio(_)));
                    let places: Vec<_> = tiles.map(|part| (part.id, part.place)).collect();
                    if let Some(id) = towards(&places, part.id, *key) {
                        self.focus_on(Spot::Part(panel, id));
                        self.use_overlay(|overlay| overlay.choose(id));
                    }
                }
                Kind::Radio(_) => {
                    let is_radio = |part: &&Part| matches!(part.kind, Kind::Radio(_));
                    // Only those next to each other belong together.
                    let place = parts.iter().position(|other| other.id == part.id).unwrap_or(0);
                    let other = match is_down {
                        true => parts.get(place + 1),
                        false => place.checked_sub(1).and_then(|before| parts.get(before)),
                    };
                    if let Some(other) = other.filter(is_radio) {
                        self.focus_on(Spot::Part(panel, other.id));
                        self.press_part(panel, other, MouseButton::Left);
                    }
                }
                _ if panel == Panel::Start => {
                    let stops = parts.iter().filter(|part| part.is_stop());
                    let places: Vec<_> = stops.map(|part| (part.id, part.place)).collect();
                    if let Some(id) = towards(&places, part.id, *key) {
                        self.focus_on(Spot::Part(panel, id));
                    }
                }
                _ => self.step_part(panel, &stops, now, is_down),
            },
            NamedKey::Home => self.focus_parts(panel, true),
            NamedKey::End => self.focus_parts(panel, false),
            NamedKey::ContextMenu => self.press_part(panel, part, MouseButton::Right),
            NamedKey::F10 if shift => self.press_part(panel, part, MouseButton::Right),
            NamedKey::Escape => match panel {
                Panel::Notice | Panel::Reading | Panel::Notices | Panel::Start | Panel::DevTools => {
                    self.focus_page();
                }
                _ => return false,
            },
            _ => return false,
        }
        true
    }

    fn is_field_chosen(&self) -> bool {
        let Some(Spot::Part(panel, id)) = self.focus else {
            return false;
        };
        self.parts(panel).iter().any(|part| part.id == id && part.is_field())
    }

    fn is_choosing_screen(&self) -> bool {
        self.shown_overlay().is_some_and(|overlay| overlay.is_screens())
    }

    /// The first key for a question about cameras and such only shows where the keys go, so that
    /// one that was meant for something else is no answer. Returns whether it was that.
    pub(super) fn go_to_consent(&mut self, event: &KeyEvent) -> bool {
        let is_consent = self.shown_overlay().is_some_and(|overlay| overlay.is_consent());
        let Key::Named(key) = &event.logical_key else {
            return is_consent;
        };
        if !is_consent || *key == NamedKey::Escape {
            return false;
        }
        match key {
            NamedKey::Enter if !self.is_choosing_screen() => {
                let first = self.shown_overlay().map_or(0, |overlay| overlay.first_button());
                self.focus_on(Spot::Part(Panel::Overlay, first));
                // Enter twice in a row is no answer either.
                if let Some(overlay) = overlay(&mut self.overlays, &self.tabs) {
                    overlay.calm_down();
                }
            }
            NamedKey::ArrowLeft
            | NamedKey::ArrowRight
            | NamedKey::ArrowUp
            | NamedKey::ArrowDown => {
                self.focus_parts(Panel::Overlay, true);
                if self.is_choosing_screen()
                    && let Some(Spot::Part(_, id)) = self.focus
                {
                    self.use_overlay(|overlay| overlay.choose(id));
                }
            }
            _ => {}
        }
        true
    }

    /// From one of the developer tools to the names of all of them.
    pub(super) fn leave_tool(&mut self, forward: bool) {
        let stops = self.stops(Panel::DevTools);
        self.step_part(Panel::DevTools, &stops, Some(0), forward);
    }

    fn step_part(&mut self, panel: Panel, stops: &[usize], now: Option<usize>, forward: bool) {
        let found = next(stops, now, forward);
        if found.is_none() && panel == Panel::Start && self.has_strip() {
            // What is on the start page comes after the bars, as what is on any page.
            let spots = self.spots().concat();
            if let Some(spot) = next(&spots, None, forward) {
                self.focus_on(spot);
            }
            return;
        }
        if let Some(id) = found.or_else(|| next(stops, None, forward)) {
            self.focus_on(Spot::Part(panel, id));
        }
    }

    /// The keys while they go to a tab or a button around the page. Returns whether they do.
    pub(super) fn strip_key(&mut self, event: &KeyEvent) -> bool {
        let Some(spot @ (Spot::Tab(_) | Spot::Bar(_))) = self.focus else {
            return false;
        };
        if self.is_address_focused || event.state != ElementState::Pressed {
            return true;
        }
        let Key::Named(key) = &event.logical_key else {
            return true;
        };
        let shift = self.modifiers.shift_key();
        let has_command = self.modifiers == ModifiersState::CONTROL;
        if self.modifiers.alt_key() {
            return true;
        }
        let groups = self.spots();
        let group = groups.iter().find(|group| group.contains(&spot)).cloned().unwrap_or_default();
        let is_list = self.side.is_some() && self.area_with_keys() == Area::Tabs;
        match key {
            NamedKey::Tab => self.step_out(spot, !shift, event),
            NamedKey::ArrowLeft | NamedKey::ArrowRight if has_command => {
                self.move_along(spot, *key == NamedKey::ArrowRight);
            }
            NamedKey::ArrowUp | NamedKey::ArrowDown if has_command && is_list => {
                self.move_along(spot, *key == NamedKey::ArrowDown);
            }
            NamedKey::ArrowDown | NamedKey::ArrowUp if !is_list => {
                // As in other browsers, this opens what a button opens.
                if self.opens_list(spot) {
                    self.press_spot(spot, MouseButton::Left);
                }
            }
            NamedKey::ArrowLeft
            | NamedKey::ArrowRight
            | NamedKey::ArrowUp
            | NamedKey::ArrowDown => {
                let forward = matches!(key, NamedKey::ArrowRight | NamedKey::ArrowDown);
                let found = next(&group, Some(spot), forward);
                if let Some(found) = found.or_else(|| next(&group, None, forward)) {
                    self.focus_on(found);
                }
            }
            NamedKey::Home | NamedKey::End => {
                if let Some(found) = next(&group, None, *key == NamedKey::Home) {
                    self.focus_on(found);
                }
            }
            NamedKey::Enter | NamedKey::Space if !event.repeat => {
                self.press_spot(spot, MouseButton::Left);
            }
            NamedKey::ContextMenu => self.press_spot(spot, MouseButton::Right),
            NamedKey::F10 if shift => self.press_spot(spot, MouseButton::Right),
            NamedKey::Delete => {
                if let Spot::Tab(tab) = spot
                    && let Some(index) = self.tabs.index_of(tab)
                {
                    let others = [index + 1, index.wrapping_sub(1)];
                    let other = others.into_iter().find_map(|index| self.tabs.id_at(index));
                    self.close_tabs([index]);
                    if let Some(other) = other {
                        self.focus_on(Spot::Tab(other));
                    }
                }
            }
            NamedKey::Escape => self.focus_page(),
            _ => {}
        }
        true
    }

    /// Goes on with the Tab key, at the end into the page.
    pub(super) fn step_out(&mut self, from: Spot, forward: bool, event: &KeyEvent) {
        let spots = self.spots().concat();
        if let Some(spot) = next(&spots, Some(from), forward) {
            return self.focus_on(spot);
        }
        self.focus_page();
        match self.key_panel() {
            // What is open over the page has the keys now, and its first part.
            Some(panel) => self.focus_parts(panel, forward),
            None => {
                if self.is_page_focused()
                    && let Some(page) = self.tabs.page()
                {
                    // The page takes it from here.
                    let event = keys::keyboard_event(event, self.modifiers);
                    page.notify_input_event(InputEvent::Keyboard(event));
                }
            }
        }
    }

    /// Goes on from the end of the page into what is around it.
    pub(super) fn leave_page(&mut self) {
        let Some(forward) = self.tabs.left_page.take() else {
            return;
        };
        if self.focus.is_some() || !self.is_page_focused() {
            return;
        }
        if let Some(spot) = next(&self.spots().concat(), None, forward) {
            self.focus_on(spot);
        }
    }

    fn opens_list(&self, spot: Spot) -> bool {
        match spot {
            Spot::Bar(Target::Bookmark(index)) => {
                let item = self.bookmarks_view.items.get(index);
                item.is_some_and(|item| item.is_folder)
            }
            Spot::Bar(target) => matches!(
                target,
                Target::Menu
                    | Target::Profile
                    | Target::Shield
                    | Target::Site
                    | Target::Update
                    | Target::Focus
                    | Target::Downloads
                    | Target::MoreBookmarks
                    | Target::OtherBookmarks
            ),
            _ => false,
        }
    }

    /// Moves a tab or a bookmark by one place, as dragging it does.
    fn move_along(&mut self, spot: Spot, forward: bool) {
        let step = |index: usize| match forward {
            true => index + 1,
            false => index.wrapping_sub(1),
        };
        match spot {
            Spot::Tab(tab) => {
                if let Some(index) = self.tabs.index_of(tab) {
                    self.tabs.move_tab(index, step(index));
                }
            }
            Spot::Bar(Target::Bookmark(index)) => {
                if self.move_bookmark(index, step(index)) {
                    self.focus_on(Spot::Bar(Target::Bookmark(step(index))));
                }
            }
            _ => {}
        }
        self.redraw_strip();
    }

    fn nudge(&mut self, id: usize, right: f64, up: f64) {
        if let Some(overlay) = overlay(&mut self.overlays, &self.tabs) {
            overlay.nudge(id, right, up);
        }
        self.window.request_redraw();
    }

    // Pressing

    /// Does something with the mouse as if it was at another place.
    fn with_cursor_at(&mut self, point: Point, act: impl FnOnce(&mut Self)) {
        let there = DevicePoint::new(point.x as f32, point.y as f32);
        let before = std::mem::replace(&mut self.cursor, there);
        act(self);
        self.cursor = before;
    }

    /// Does what a click on a tab or a button around the page does.
    pub(super) fn press_spot(&mut self, spot: Spot, button: MouseButton) {
        let Some(place) = self.place_of(spot) else {
            return;
        };
        let target = match spot {
            Spot::Bar(Target::Address) => return self.focus_address(true),
            Spot::Bar(target) => target,
            Spot::Tab(tab) => match self.tabs.index_of(tab) {
                Some(index) => Target::Tab(index),
                None => return,
            },
            Spot::Part(..) => return,
        };
        match (target, button) {
            // Nothing is dragged, and there is no second click.
            (Target::Tab(index), MouseButton::Left) => {
                match index == self.tabs.active_index() {
                    true => self.focus_page(),
                    false => self.tabs.activate(index),
                }
                return;
            }
            (Target::Bookmark(index), MouseButton::Left) => {
                self.press_bookmark(index);
            }
            _ => {
                // Menus open below it.
                let corner = Point::new(place.x0 + 4.0, place.y1 - 1.0);
                self.with_cursor_at(corner, |browser| browser.click_target(target, button));
            }
        }
        if target == Target::Downloads && self.download_list.is_some() {
            self.focus_parts(Panel::Downloads, true);
        }
        self.choose_first();
        self.window.request_redraw();
    }

    /// Goes to the first row of a menu that has just opened, as it was opened with a key.
    pub(super) fn choose_first(&mut self) {
        if let Some(menu) = self.menus.last_mut()
            && menu.chosen_index().is_none()
        {
            menu.step(true);
        }
    }

    /// Does what a click on a part of a panel does.
    pub(super) fn press_part(&mut self, panel: Panel, part: &Part, button: MouseButton) {
        let is_left = button == MouseButton::Left;
        if !is_left && panel != Panel::Start {
            return;
        }
        self.with_cursor_at(part.point, |browser| match panel {
            Panel::Downloads => browser.click_download_list(),
            Panel::Notice => _ = browser.press_on_notice(button),
            Panel::Reading => _ = browser.press_on_reading_bar(button),
            Panel::Notices => _ = browser.press_on_notices(),
            Panel::Find => _ = browser.press_on_find_bar(),
            Panel::Editor => _ = browser.press_on_panels(button),
            Panel::Password => browser.press_on_password_window(),
            Panel::Passkey => browser.press_on_passkey_window(),
            Panel::Import => browser.click_import(),
            Panel::Printing => browser.click_printing(),
            // A part of a list can be out of sight, where no click gets.
            Panel::Overlay if browser.is_choosing_screen() && !part.is_button() => {
                browser.use_overlay(|overlay| overlay.choose(part.id));
            }
            Panel::Overlay => {
                let cursor = browser.cursor;
                browser.use_overlay(|overlay| {
                    let outcome = overlay.click(cursor);
                    overlay.release();
                    outcome
                });
            }
            Panel::Start => {
                browser.click_start_page(button);
                browser.release_start_page();
            }
            Panel::DevTools => _ = browser.press_devtools(button),
            // Their rows are chosen by themselves.
            Panel::Menu(_) | Panel::Suggestions => {}
        });
        match panel {
            Panel::Start => self.point_at_start_page(false),
            Panel::Import => {
                if let Some(dialog) = &mut self.import {
                    dialog.mouse_moved(self.cursor);
                }
            }
            _ => {}
        }
        self.choose_first();
        self.mend_focus();
        self.window.request_redraw();
    }

    // Drawing

    /// The tab that has to show: the one with the keys, or the active one.
    pub(super) fn tab_in_sight(&self) -> usize {
        let chosen = match self.focus {
            Some(Spot::Tab(tab)) => self.tabs.index_of(tab),
            _ => None,
        };
        chosen.unwrap_or(self.tabs.active_index())
    }

    /// Draws the ring around what has the keys. The address bar and the question of the start page
    /// have their own.
    pub(super) fn draw_focus(&self) {
        if self.is_answering() {
            return;
        }
        let Some(place) = self.focus.and_then(|spot| self.place_of(spot)) else {
            return;
        };
        let size = self.window.inner_size();
        let window = (f64::from(size.width), f64::from(size.height));
        focus_ring::draw(&self.strip, place, self.theme, self.window.scale_factor(), window);
    }
}
