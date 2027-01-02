//! The button and the menu for updates, and the restart into a new version.

use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::Command;

use sanderling::{NAME, whole_file};
use serde::{Deserialize, Serialize};
use url::Url;

use super::bookmark_bar::Choice;
use super::windows::{Shared, Wish};
use super::{App, Browser};
use crate::menu::Row;
use crate::{private, profiles};
use crate::session::SavedTab;
use crate::settings_page::is_own;
use crate::strip::{self, UpdateView};
use crate::tab_color::TabColor;
use crate::tabs::Tabs;
use crate::updates::{Status, Updates};
use crate::whats_new;

/// The tabs of a window, from one version of the browser to the next.
#[derive(Deserialize, Serialize)]
pub struct OpenTabs {
    /// None is an empty tab.
    tabs: Vec<(Option<Url>, String)>,
    /// Those of the tabs, in the same order. Versions before colours do not have it.
    #[serde(default)]
    colors: Vec<Option<TabColor>>,
    active: usize,
    /// How many of the first ones are pinned.
    #[serde(default)]
    pinned: usize,
    /// Those of the other windows.
    #[serde(default)]
    others: Vec<OpenTabs>,
}

impl OpenTabs {
    fn new(tabs: &Tabs) -> Self {
        Self {
            tabs: tabs.addresses(),
            colors: tabs.colors(),
            active: tabs.active_index(),
            pinned: tabs.pinned_count(),
            others: Vec::new(),
        }
    }

    /// Reads those from before a restart, and removes the file. None if there are none.
    pub fn take(file: &Path) -> Option<Self> {
        let text = std::fs::read(file).ok()?;
        let mut open: Self = serde_json::from_slice(&text).ok()?;
        // Only what this browser wrote. Once is enough.
        let _ = std::fs::remove_file(file);
        // A window without tabs would close again.
        open.others.retain(|other| !other.tabs.is_empty());
        (!open.tabs.is_empty()).then_some(open)
    }

    /// Opens them. Returns those of the other windows.
    pub fn open(self, tabs: &Tabs) -> Vec<Self> {
        let active = self.active.min(self.tabs.len().saturating_sub(1));
        for (index, (url, title)) in self.tabs.into_iter().enumerate() {
            let is_pinned = index < self.pinned;
            let color = self.colors.get(index).copied().flatten();
            match url {
                Some(url) if index != active => {
                    tabs.open_later(SavedTab {
                        url,
                        title,
                        color,
                        is_pinned,
                    });
                }
                url => {
                    tabs.open(url, index == active);
                    // Those that are open so far were before it.
                    tabs.set_color(tabs.count() - 1, color);
                    tabs.set_pinned(tabs.count() - 1, is_pinned);
                }
            }
        }
        self.others
    }
}

/// What to do once this process has ended all else.
pub struct Restart {
    command: Command,
    tabs: Option<PathBuf>,
}

impl Restart {
    pub fn start(mut self) -> Result<(), Box<dyn Error>> {
        if let Some(tabs) = self.tabs {
            self.command.arg("--reopen").arg(tabs);
        }
        profiles::on_current(&mut self.command)
            .spawn()
            .map_err(|error| format!("{NAME} could not start again: {error}"))?;
        Ok(())
    }
}

impl Browser {
    /// Shows what the newest version has brought.
    pub(super) fn show_news(&mut self) {
        let is_it = |index: &usize| {
            let url = self.tabs.url_at(*index);
            url.is_some_and(|url| is_own(&url) && url.host_str() == Some(whats_new::HOST))
        };
        if let Some(index) = (0..self.tabs.count()).find(is_it) {
            return self.tabs.activate(index);
        }
        let is_free = self.tabs.url().is_none();
        self.go(whats_new::address(1), !is_free, true);
    }

    pub(super) fn update_view(&self) -> Option<UpdateView> {
        let updates = self.shared.updates.as_ref()?;
        match updates.status() {
            Status::Ready { is_urgent, .. } if is_urgent => Some(UpdateView::Urgent),
            Status::Ready { .. } => Some(UpdateView::Ready),
            _ if updates.is_blocked() => Some(UpdateView::Blocked),
            _ => None,
        }
    }

    pub(super) fn open_update_menu(&mut self) {
        self.close_popup();
        let scale = self.window.scale_factor();
        let area = self.with_view(|view, _| view.update_area());
        if let Some(area) = area {
            self.open_menu(self.update_rows(), strip::scaled(area, scale), false);
        }
    }

    pub(super) fn update_rows(&self) -> Vec<Row<Choice>> {
        if private::is_private() {
            return vec![Row::new("Normal windows take care of updates", None)];
        }
        let Some(updates) = self
            .shared
            .updates
            .as_ref()
            .filter(|updates| updates.is_possible())
        else {
            let mut rows = vec![Row::new("This copy does not update itself", None)];
            if self.is_out_of_reach() {
                rows.push(Row::new(MOVE_IT, None));
            }
            rows.push(Row::separator());
            rows.push(Row::new("What's new", Choice::WhatsNew));
            return rows;
        };
        let mut rows = vec![Row::new(&status_line(updates), None)];
        if updates.is_blocked() {
            rows.push(Row::new("No news about updates for 30 days", None));
            rows.push(Row::new("Please get it from sanderlingbrowser.com", None));
        }
        rows.push(Row::separator());
        if matches!(updates.status(), Status::Ready { .. }) {
            // It would end them.
            let is_busy = self.downloads_view.is_some_and(|view| view.is_running);
            rows.push(if is_busy {
                Row::new("Restart once the downloads are done", None)
            } else {
                Row::new("Restart now, with the same tabs", Choice::Restart)
            });
        } else {
            let check = updates.is_on().then_some(Choice::CheckForUpdates);
            rows.push(Row::new("Check for updates now", check));
        }
        let toggle = if updates.is_on() {
            "Turn off automatic updates"
        } else {
            "Turn on automatic updates"
        };
        rows.push(Row::new(toggle, Choice::ToggleUpdates));
        rows.push(Row::new("What's new", Choice::WhatsNew));
        rows
    }

    pub(super) fn is_out_of_reach(&self) -> bool {
        (self.shared.updates.as_ref()).is_some_and(Updates::is_out_of_reach)
    }

    pub(super) fn check_for_updates(&self) {
        if let Some(updates) = &self.shared.updates {
            updates.check();
        }
    }

    pub(super) fn toggle_updates(&mut self) {
        let is_on = !self.shared.updates.as_ref().is_none_or(Updates::is_on);
        if let Some(updates) = &self.shared.updates {
            updates.turn(is_on);
        }
        self.settings.updates = (!is_on).then_some(false);
        self.save_settings();
        self.redraw_strip();
    }

    /// Ends the browser, which starts again once everything is saved.
    pub(super) fn restart(&self) {
        self.shared.wish(Wish::Restart);
        self.window.request_redraw();
    }
}

/// What helps a copy that is where it cannot be changed.
pub(super) const MOVE_IT: &str = if cfg!(target_os = "macos") {
    "Move it to the Applications folder first"
} else {
    "Move it to a folder of yours first"
};

/// What the updates are doing.
pub(super) fn status_line(updates: &Updates) -> String {
    match updates.status() {
        Status::Ready { version, .. } => format!("{NAME} {version} is ready"),
        Status::Checking => "Looking for a new version…".into(),
        Status::Fetching(version) => format!("Getting {NAME} {version}…"),
        Status::Failed => "Could not look for a new version".into(),
        Status::Quiet => format!("{NAME} {}", updates.version()),
    }
}

impl App {
    /// Writes down what is open. The private windows stay, in the old version.
    pub(super) fn prepare_restart(&self, shared: &Shared) {
        let Some(updates) = &shared.updates else {
            return;
        };
        let data = self.windows.iter().find_map(|window| window.data.as_ref());
        let current = shared.windows.current();
        // The one that was used last opens first.
        let (first, others): (Vec<_>, Vec<_>) =
            (self.windows.iter()).partition(|window| window.id == current);
        let mut windows = first.into_iter().chain(others);
        let (Some(data), Some(first)) = (data, windows.next()) else {
            return;
        };
        let open = OpenTabs {
            others: windows.map(|window| OpenTabs::new(&window.tabs)).collect(),
            ..OpenTabs::new(&first.tabs)
        };
        let file = data.join(format!("reopen-{}.json", std::process::id()));
        let text = serde_json::to_vec(&open).map_err(std::io::Error::other);
        let written = text.and_then(|text| whole_file::write(&file, &text));
        if let Err(error) = written {
            // Better the old version than losing the tabs.
            eprintln!("sanderling: could not save the tabs for a restart: {error}");
            return;
        }
        *shared.restart.borrow_mut() = Some(Restart {
            command: updates.installation().restart(),
            tabs: Some(file),
        });
    }
}
