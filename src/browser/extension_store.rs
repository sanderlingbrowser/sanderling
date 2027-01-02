//! Adding extensions from the pages of the Chrome Web Store. The button there works only in Chrome, so
//! the browser has one of its own, which no page can press.

use std::collections::HashSet;

use sanderling::extensions::{Get, fetch_from_store, store_id};
use servo::Downloader;
use url::Url;

use super::Browser;
use super::extension_installs::Card;
use crate::notice::Notice;

const STORE: &str = "https://chromewebstore.google.com/category/extensions";

/// The notice on pages of the store.
#[derive(Default)]
pub(super) struct Store {
    /// The id of the extension that it is about, while it shows.
    offered: Option<String>,
    /// Those that the user has closed it for, or that are on their way.
    answered: HashSet<String>,
    /// About extensions that were switched off, for when no other card shows.
    pub(super) warnings: Vec<Card>,
}

impl Store {
    pub(super) fn is_offering(&self) -> bool {
        self.offered.is_some()
    }
}

/// Fetches packages of extensions.
pub(super) fn store_getter(downloader: Downloader) -> Get {
    Box::new(move |url, limit| downloader.get(url.clone(), limit))
}

impl Browser {
    pub(super) fn open_store(&mut self) {
        let store = Url::parse(STORE).expect("the address is right");
        self.tabs.open(Some(store), true);
    }

    /// Offers the extension that the active page is about, if the user does not have it.
    pub(super) fn update_store_offer(&mut self) {
        // Nothing can be added in private windows.
        if self.data.is_none() {
            return;
        }
        let page = self.tabs.url().and_then(|url| store_id(&url));
        if page.is_none() {
            // The user may come back to it.
            self.store.answered.clear();
        }
        let wanted =
            page.filter(|id| !self.store.answered.contains(id) && !self.extensions.is_there(id));
        if self.store.offered.is_some() && self.store.offered != wanted {
            self.close_store_offer();
        }
        // The other notice stays until it has an answer.
        if wanted.is_none() || self.store.is_offering() || self.notice.is_some() {
            return;
        }
        let room = self.room();
        self.notice = Some(Notice::new(
            self.context.clone(),
            "Add this extension to Sanderling?",
            &["Add"],
            &mut self.fonts,
            room,
        ));
        self.store.offered = wanted;
        self.window.request_redraw();
    }

    fn close_store_offer(&mut self) {
        self.store.offered = None;
        self.notice = None;
        self.window.request_redraw();
    }

    pub(super) fn answer_store_offer(&mut self, is_yes: bool) {
        let Some(id) = self.store.offered.clone() else {
            return;
        };
        self.close_store_offer();
        self.store.answered.insert(id.clone());
        if !is_yes {
            return;
        }
        let get = store_getter(self.servo.network_manager().downloader());
        let fetch = self.opener_for(move |opener, id: String| fetch_from_store(&id, opener, &get));
        std::thread::spawn(move || fetch(id));
        self.say(
            "Getting the extension\u{2026}",
            "You can look at what it wants before it is added.".into(),
        );
    }
}
