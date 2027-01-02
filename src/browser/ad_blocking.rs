//! The button of the ad blocker and its menu.

use sanderling::ad_block::{lists, site};

use super::Browser;
use super::bookmark_bar::Choice;
use crate::menu::Row;
use crate::settings_page;
use crate::strip::{self, ShieldView};
use crate::walk_page;

impl Browser {
    pub(super) fn shield_view(&self) -> ShieldView {
        let is_allowed = self
            .tabs
            .url()
            .is_some_and(|url| self.ad_blocker.is_allowed_by_user(&url));
        let page = self.tabs.page();
        ShieldView {
            is_on: self.ad_blocker.is_on() && !is_allowed,
            blocked: page.map_or(0, |page| self.ad_blocker.blocked(page.id())),
            pop_ups: self.tabs.blocked_pop_ups().count,
        }
    }

    /// Opens the page that lets the user walk in the map of this one.
    pub(super) fn walk_in_map(&mut self) {
        let page = self.tabs.page();
        let number = page.and_then(|page| self.ad_blocker.maps.open(page.id(), &page.url()?));
        if let Some(number) = number {
            self.go(walk_page::address(number), true, true);
        }
    }

    pub(super) fn open_shield_menu(&mut self) {
        self.close_popup();
        let is_on = self.ad_blocker.is_on();
        let mut rows = Vec::new();
        if let Some(site) = self.tabs.url().as_ref().and_then(site)
            && is_on
        {
            let shield = self.shield_view();
            let (status, change) = if shield.is_on {
                let status = match shield.blocked {
                    0 => "No ads or trackers blocked on this page".to_owned(),
                    1 => "1 ad or tracker blocked on this page".to_owned(),
                    count => format!("{count} ads and trackers blocked on this page"),
                };
                (status, format!("Allow ads on {site}"))
            } else {
                (
                    format!("Ads are allowed on {site}"),
                    format!("Block ads on {site} again"),
                )
            };
            rows.push(Row::new(&status, None));
            rows.push(Row::separator());
            rows.push(Row::new(&change, Choice::ToggleAdsOn(site)));
        }
        let toggle = if is_on {
            "Turn off ad blocking"
        } else {
            "Turn on ad blocking"
        };
        rows.push(Row::new(toggle, Choice::ToggleAdBlocking));
        rows.push(Row::separator());
        rows.extend(self.pop_up_rows());
        let scale = self.window.scale_factor();
        let anchor = self.with_view(|view, _| strip::scaled(view.shield_area(), scale));
        self.open_menu(rows, anchor, false);
    }

    pub(super) fn toggle_ad_blocking(&mut self) {
        self.settings.ad_blocking = self.ad_blocker.is_on().then_some(false);
        self.ad_choices_changed();
    }

    pub(super) fn toggle_ads_on(&mut self, site: String) {
        let sites = &mut self.settings.ads_allowed_on;
        match sites.iter().position(|other| *other == site) {
            Some(index) => _ = sites.remove(index),
            None => sites.push(site),
        }
        self.ad_choices_changed();
    }

    pub(super) fn ad_choices_changed(&mut self) {
        self.save_settings();
        self.ad_blocker.choose(
            self.settings.ad_blocking.unwrap_or(true),
            self.settings.ads_allowed_on.iter().cloned(),
        );
        lists::load(&self.ad_blocker, &self.list_folders);
        // What was left out comes back, and the other way round.
        if !self.tabs.url().is_some_and(|url| settings_page::is_own(&url)) {
            self.tabs.reload();
        }
        self.redraw_strip();
    }
}
