//! The button and the menu with the profiles. What a profile is, is in `crate::profiles`.

use std::sync::atomic::Ordering;
use std::time::Instant;

use super::Browser;
use super::bookmark_bar::Choice;
use crate::menu::{Menu, Row, Sign};
use crate::moving::Moving;
use crate::notice::Notice;
use crate::private;
use crate::profiles::{self, About, Profile};
use crate::strip::{self, Target};

/// How the profile of this process looks. None as long as there is only one, and in private windows,
/// which look like themselves.
pub(super) fn shown(profiles: &[Profile]) -> Option<&About> {
    let current = profiles.iter().find(|profile| profile.id == profiles::current())?;
    (profiles.len() > 1 && !private::is_private()).then_some(&current.about)
}

impl Browser {
    /// Call this when the window has come to the front: other profiles may have changed since.
    pub(super) fn refresh_profiles(&mut self) {
        let now = profiles::all();
        if now != self.profiles {
            self.profiles = now;
            self.redraw_strip();
        }
    }

    pub(super) fn open_profile_menu(&mut self) {
        self.close_popup();
        let scale = self.window.scale_factor();
        let area = self.with_view(|view, _| view.area(Target::Profile));
        if let Some(area) = area {
            let rows = self.profile_rows();
            self.panel_from = Some(Target::Profile);
            self.open_menu(rows, strip::scaled(area, scale), false);
        }
    }

    pub(super) fn profile_rows(&mut self) -> Vec<Row<Choice>> {
        self.refresh_profiles();
        let mut rows: Vec<_> = (self.profiles.iter())
            .map(|profile| {
                let is_current = profile.id == profiles::current() && !private::is_private();
                let moving = profiles::has_figure(profile).then(|| Moving::new(profile.id.clone()));
                Row::new(&profile.about.name, Choice::OpenProfile(profile.id.clone()))
                    .with_sign(Sign::Profile(profile.about.clone(), moving))
                    .with_check(is_current)
            })
            .collect();
        rows.push(Row::separator());
        rows.push(Row::new("Add a profile…", Choice::OpenSettings("profiles")));
        if self.profiles.len() > 1 {
            rows.push(Row::new("Manage profiles…", Choice::OpenSettings("profiles")));
        }
        rows
    }

    /// Moves the avatar that the mouse is on. Returns when to come again.
    pub(super) fn tick_menus(&mut self) -> Option<Instant> {
        let is_calm = servo::REDUCES_MOTION.load(Ordering::Relaxed);
        let next = self.menus.iter_mut().filter_map(|menu| menu.tick(is_calm)).min();
        if self.menus.iter().any(Menu::needs_drawing) {
            self.window.request_redraw();
        }
        next
    }

    pub(super) fn open_profile(&mut self, id: &str) {
        if id == profiles::current() && !private::is_private() {
            return;
        }
        if let Err(error) = profiles::open(id) {
            self.refresh_profiles();
            let (context, room) = (self.context.clone(), self.room());
            self.notice = Some(Notice::new(context, &error, &["OK"], &mut self.fonts, room));
            self.window.request_redraw();
        }
    }
}
