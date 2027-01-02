//! The import from another browser: what its dialog asks for, and what comes over.

use std::sync::Arc;

use super::{Browser, copy};
use crate::address;
use crate::import::{self, sign_ins};
use crate::import_dialog::{ImportDialog, Wish};
use crate::settings::Settings;

impl Browser {
    /// Opens the dialog, or starts it anew.
    pub(super) fn show_import(&mut self) {
        if self.data.is_none() {
            return;
        }
        self.close_popup();
        let room = self.room();
        let dialog = ImportDialog::open(self.context.clone(), &mut self.fonts, room);
        self.import = Some(dialog);
        // Enter is for the dialog now.
        self.focus_address(false);
    }

    /// The mouse was pressed on the dialog or next to it.
    pub(super) fn click_import(&mut self) {
        if let Some(dialog) = &mut self.import {
            let wish = dialog.click(self.cursor, &mut self.fonts);
            self.use_import(wish);
        }
    }

    pub(super) fn use_import(&mut self, wish: Wish) {
        self.window.request_redraw();
        let Some(dialog) = &self.import else { return };
        match wish {
            Wish::Nothing => {}
            Wish::Close => self.import = None,
            Wish::Import => self.import(),
            Wish::OpenBrowser => {
                copy(dialog.source().browser.extensions);
                dialog.source().open();
            }
            Wish::CopyFolder => {
                if let Some(handover) = dialog.handover() {
                    copy(&handover.folder.display().to_string());
                }
            }
        }
    }

    fn import(&mut self) {
        let (Some(dialog), Some(data)) = (&mut self.import, self.data.clone()) else {
            return;
        };
        let wanted = dialog.wanted();
        let folder = dialog.source().folder();
        let found = dialog.take_found();
        if wanted.bookmarks {
            self.import_bookmarks(found.bookmarks);
        }
        if wanted.settings {
            self.import_settings(found.settings);
        }
        if wanted.history
            && let Some(history) = &self.history
        {
            history.borrow_mut().import(&folder);
        }
        let Some(dialog) = &mut self.import else {
            return;
        };
        if wanted.sign_ins {
            match sign_ins::Handover::start(&data, Arc::new(self.waker.clone())) {
                Ok(handover) => return dialog.wait_for_sign_ins(handover, &mut self.fonts),
                Err(error) => dialog.add_result(format!("Sign-ins: {error}")),
            }
        }
        dialog.finish(&mut self.fonts);
    }

    /// The history comes a little later, as there can be much of it.
    pub(super) fn history_imported(&mut self, result: &Result<usize, String>) {
        // Those of the other browser's pages may be there now.
        self.page_icons.clear();
        self.add_import_result(match result {
            Ok(0) => "History: nothing that was not here already.".into(),
            Ok(1) => "History: 1 page added.".into(),
            Ok(added) => format!("History: {added} pages added."),
            Err(error) => format!("History: could not be read. {error}"),
        });
        if let Some(dialog) = &mut self.import {
            dialog.arrange_results(&mut self.fonts);
            self.window.request_redraw();
        }
    }

    fn import_bookmarks(&mut self, found: import::Bookmarks) {
        let Some(bookmarks) = &mut self.bookmarks else {
            return;
        };
        let added = bookmarks.import(found.bar, found.other);
        self.bookmarks_changed();
        self.add_import_result(match (added, found.count) {
            (_, 0) => "Bookmarks: none found.".into(),
            (0, _) => "Bookmarks: all of them were here already.".into(),
            (1, _) => "Bookmarks: 1 added.".into(),
            _ => format!("Bookmarks: {added} added."),
        });
    }

    fn import_settings(&mut self, found: Settings) {
        let mut names = Vec::new();
        if found.search.is_some() && found.search != self.settings.search {
            self.settings.search = found.search;
            address::set_search(self.settings.search.clone());
            names.push("search engine");
        }
        if !found.start_pages.is_empty() {
            self.settings.start_pages = found.start_pages;
            names.push("start pages");
        }
        if let Some(folder) = found.downloads {
            if let Some(downloads) = &self.downloads {
                downloads.set_folder(folder.clone());
            }
            self.settings.downloads = Some(folder);
            names.push("downloads folder");
        }
        if let Some(zoom) = found.zoom {
            self.settings.zoom = Some(zoom);
            self.tabs.zoom.set(zoom);
            names.push("zoom of new pages");
        }
        self.save_settings();
        let result = if names.is_empty() {
            "Settings: nothing that differs from Sanderling's.".into()
        } else {
            format!("Settings: {}.", names.join(", "))
        };
        self.add_import_result(result);
    }

    /// Keeps the settings, except in private windows, and has the other windows take them over.
    pub(super) fn save_settings(&self) {
        self.shared.settings_from.set(Some(self.id));
        self.shared.are_settings_stale.set(true);
        if let Some(data) = &self.data
            && let Err(error) = self.settings.save(data)
        {
            eprintln!("sanderling: could not save the settings: {error}");
        }
    }

    /// Has the next start open a window as large as this one. As above, except in private windows.
    pub(super) fn save_window(&self) {
        if let Some(data) = &self.data
            && let Err(error) = Settings::save_window(
                data,
                self.window.chosen_size(),
                self.window.was_maximized(),
            )
        {
            eprintln!("sanderling: could not save the size of the window: {error}");
        }
    }

    fn add_import_result(&mut self, result: String) {
        if let Some(dialog) = &mut self.import {
            dialog.add_result(result);
        }
    }

    /// Takes the cookies that the other browser has handed over, and notices when they are in.
    pub(super) fn update_import(&mut self) {
        let cookies = self
            .import
            .as_ref()
            .and_then(ImportDialog::handover)
            .and_then(sign_ins::Handover::take);
        if let Some(cookies) = cookies {
            self.sign_ins = Some(sign_ins::add(cookies, &self.servo));
        }
        let Some(adding) = self.sign_ins.take_if(|adding| adding.is_done()) else {
            return;
        };
        // Otherwise they are saved only when the browser closes.
        self.servo.network_manager().store_http_cache_to_disk();
        self.add_import_result(format!(
            "Sign-ins: cookies of {}. Reload pages that are open. Some sites, Google and \
             YouTube among them, will ask you to sign in again.",
            match adding.sites {
                1 => "1 site".to_owned(),
                sites => format!("{sites} sites"),
            }
        ));
        if let Some(dialog) = &mut self.import {
            dialog.finish(&mut self.fonts);
        }
        self.window.focus_window();
        self.window.request_redraw();
    }
}
