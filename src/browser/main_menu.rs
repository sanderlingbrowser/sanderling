//! The menu of the button at the right end of the bar: everything that the browser can do, in one
//! place, for those who do not know the keys or the menus of a right click.

use winit::window::Theme;

use super::bookmark_bar::Choice;
use super::{Browser, servo_theme};
use crate::address;
use crate::appearance::{Appearance, SystemTheme};
use crate::menu::Row;
use crate::private;
use crate::settings::Settings;
use crate::strip::{self, Target};

impl Browser {
    pub(super) fn open_main_menu(&mut self) {
        self.close_popup();
        let has_page = self.tabs.page().is_some();
        let row = |label: &str, choice| Row::with_keys(label, choice);
        let on_page = |label: &str, choice| Row::with_keys(label, has_page.then_some(choice));
        let can_import = self.data.is_some();
        let mut rows = vec![
            row("New window (Ctrl+N)", Choice::NewWindow(false)),
            row("New private window (Ctrl+Shift+N)", Choice::NewWindow(true)),
            Row::separator(),
            Row::new("Profiles", Choice::Profiles).with_arrow(),
            self.focus_row(),
            row("Downloads (Ctrl+J)", Choice::ShowDownloads),
            Row::new("History", self.history.as_ref().map(|_| Choice::History)).with_arrow(),
            Row::new(
                "Import from Brave or Chrome…",
                can_import.then_some(Choice::Import),
            ),
            Row::separator(),
            Row::with_keys(
                if self.tabs.reader() == Some(true) { "Leave Read Mode (F9)" } else { "Read Mode (F9)" },
                self.can_read().then_some(Choice::Read),
            ),
            on_page("Find on page (Ctrl+F)", Choice::Find),
            on_page("Save page as… (Ctrl+S)", Choice::SavePage),
            on_page("Print or save as PDF (Ctrl+P)", Choice::PrintPage),
            row("Full screen (F11)", Choice::FullScreen),
            Row::separator(),
            row("Settings (Ctrl+,)", Choice::OpenSettings("")),
            Row::new("Set up in your own words…", Choice::Welcome),
            row("Extensions", Choice::OpenSettings("extensions")),
            row("Memory used by sites", Choice::ShowMemory),
            Row::new("Updates", Choice::Updates).with_arrow(),
            Row::new("Report a problem…", Choice::Report),
        ];
        let scale = self.window.scale_factor();
        let anchor = self.with_view(|view, _| strip::scaled(view.menu_area(), scale));
        self.panel_from = Some(Target::Menu);
        self.offer_player(&mut rows);
        self.open_menu(rows, anchor, false);
    }

    pub(super) fn appear(&mut self, appearance: Option<Appearance>) {
        self.settings.appearance = appearance;
        self.save_settings();
        self.shared.system_theme.refresh();
        self.apply_appearance();
    }

    /// Puts the frame of the window, the browser's own interface and the pages into the theme that
    /// the settings and the system say. Call this when one of them changes.
    pub(super) fn apply_appearance(&mut self) {
        let pages = show_appearance(&self.settings, &self.shared.system_theme, &self.window);
        if pages != self.page_theme {
            self.page_theme = pages;
            self.tabs.set_theme(servo_theme(pages));
            if let Some(popup) = &self.popup {
                popup.set_theme(servo_theme(pages));
            }
            self.side_panel.set_theme(servo_theme(pages));
        }
        // Whoever has chosen a theme gets that one in every mood.
        let is_darker = self.settings.appearance.is_none() && crate::mood::is_night();
        let theme = if is_darker { Theme::Dark } else { pages };
        self.window.frame.set_theme(&self.window, frame_theme(theme));
        if theme != self.theme {
            self.set_theme(theme);
        }
    }

    pub(super) fn search_with(&mut self, engine: Option<String>) {
        address::set_search(engine.clone());
        self.settings.search = engine;
        self.save_settings();
    }
}

/// Private windows are dark in every theme.
pub(super) fn frame_theme(theme: Theme) -> Theme {
    if private::is_private() {
        Theme::Dark
    } else {
        theme
    }
}

/// Gives the frame of the window the theme that the user has chosen. Returns the one for the rest.
pub(super) fn show_appearance(
    settings: &Settings,
    system: &SystemTheme,
    window: &winit::window::Window,
) -> Theme {
    let chosen = settings.appearance.map(Appearance::theme);
    if cfg!(target_os = "linux") {
        let theme = chosen.unwrap_or_else(|| system.get(window));
        // With X11, winit takes None for dark.
        window.set_theme(Some(theme));
        return theme;
    }
    // First, because a window with a theme of its own hides the system's on macOS.
    window.set_theme(chosen);
    chosen.unwrap_or_else(|| system.get(window))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_engines_take_words() {
        for (name, address) in address::SEARCH_ENGINES {
            let is_search = address.is_none_or(|address| address.contains(address::WORDS));
            assert!(is_search, "{name}");
        }
    }
}
