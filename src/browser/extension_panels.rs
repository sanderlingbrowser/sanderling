//! What the browser shows for extensions besides popups: the menus of their buttons, and their
//! notifications.

use std::rc::Rc;

use sanderling::extensions::{MenuKind, Notification};
use sanderling_media::capture;
use serde_json::Value;
use servo::ContextMenuElementInformation;
use vello_cpu::kurbo::Rect;

use super::Browser;
use super::bookmark_bar::Choice;
use super::capturing::CAPTURE;
use super::extension_installs::Card;
use crate::menu::Row;
use crate::notices::Wish;
use crate::web_notifications::WEBSITE;

/// In place of an extension's id, for what the browser itself asks. No extension has it.
pub(super) const QUESTION: &str = "";

impl Browser {
    /// Opens what the right mouse button does with the button of an extension.
    pub(super) fn open_button_menu(&mut self, index: usize) {
        let Some(id) = self.extensions.ids().get(index).cloned() else {
            return;
        };
        let Some((name, options)) = self.extensions.about(&id) else {
            return;
        };
        let mut rows = vec![Row::new(&name, None), Row::separator()];
        let entries = self.extensions.button_menu(&id);
        for entry in &entries {
            rows.push(match &entry.kind {
                MenuKind::Separator => Row::separator(),
                MenuKind::Group => Row::new(&entry.label, None).with_depth(entry.depth),
                MenuKind::Item {
                    id: item,
                    is_checked,
                } => {
                    let choice = Choice::Extension(id.clone(), item.clone());
                    Row::new(&entry.label, entry.is_enabled.then_some(choice))
                        .with_depth(entry.depth)
                        .with_check(*is_checked)
                }
            });
        }
        if !entries.is_empty() {
            rows.push(Row::separator());
        }
        if let Some(is_shown) = self.extensions.shows_side_panel(&id) {
            let label = if is_shown { "Close side panel" } else { "Open side panel" };
            rows.push(Row::new(label, Choice::SidePanel(id.clone())));
        }
        rows.push(Row::new("Options", options.map(Choice::OpenPage)));
        if self.data.is_some() {
            rows.push(Row::new("Turn off", Choice::TurnOffExtension(id.clone())));
            let can_remove = self.extensions.can_remove(&id);
            rows.push(Row::new(
                "Remove…",
                can_remove.then_some(Choice::RemoveExtension(id)),
            ));
        }
        self.close_popup();
        let (x, y) = (f64::from(self.cursor.x), f64::from(self.cursor.y));
        self.open_menu(rows, Rect::new(x, y, x, y), false);
    }

    pub(super) fn click_button_menu(&self, extension_id: &str, item: &Value) {
        let Some(page) = self.tabs.page() else { return };
        let info = ContextMenuElementInformation {
            page_url: page.url(),
            ..Default::default()
        };
        self.extensions
            .menu_clicked(page.id(), extension_id, item, &info);
    }

    /// Shows the notifications as they are now.
    pub(super) fn update_notices(&mut self) {
        let mut notifications = self.extensions.notifications();
        let questions = self.extensions.questions().into_iter();
        notifications.extend(questions.map(|(id, name, wish)| {
            Rc::new(Notification {
                extension_id: QUESTION.into(),
                id: id.to_string(),
                source: "Sanderling".into(),
                title: format!("Allow {name} to do more?"),
                message: wish,
                context: String::new(),
                icon: None,
                progress: None,
                buttons: vec!["Allow".into(), "Don't allow".into()],
            })
        }));
        notifications.extend(self.shared.notifications.over_window());
        notifications.extend(self.capture_notices());
        notifications.extend(self.extension_card.as_ref().map(Card::notification));
        self.notices.update(notifications, &self.context);
        self.window.request_redraw();
    }

    /// The mouse was pressed. Returns whether that was on a notification.
    pub(super) fn press_on_notices(&mut self) -> bool {
        let Some((notification, wish)) = self.notices.click(self.cursor) else {
            return false;
        };
        let (extension, id) = (&notification.extension_id, &notification.id);
        if extension == QUESTION {
            if self.click_card(id, &wish) {
                return true;
            }
            if let Some(id) = id.strip_prefix(CAPTURE) {
                if let (Wish::Button(_), Ok(id)) = (wish, id.parse()) {
                    capture::stop(id);
                }
                return true;
            }
            let answer = match wish {
                Wish::Button(index) => Some(index == 0),
                Wish::Close => Some(false),
                Wish::Nothing | Wish::Open => None,
            };
            if let (Some(answer), Ok(id)) = (answer, id.parse())
                && self.extensions.is_question_calm(id)
            {
                self.extensions.answer_question(id, answer);
                // The list of extensions shows what was allowed.
                self.shared.are_settings_stale.set(true);
                self.update_notices();
            }
            return true;
        }
        if extension == WEBSITE {
            let notifications = &self.shared.notifications;
            match wish {
                Wish::Nothing => {}
                Wish::Open => notifications.click_over_window(id, None),
                Wish::Button(index) => notifications.click_over_window(id, Some(index)),
                Wish::Close => notifications.close_over_window(id),
            }
            // The windows show the rest with the next turn.
            servo::EventLoopWaker::wake(&self.waker);
            return true;
        }
        match wish {
            Wish::Nothing => {}
            Wish::Open => self.extensions.notification_clicked(extension, id),
            Wish::Button(index) => {
                self.extensions
                    .notification_button_clicked(extension, id, index);
            }
            Wish::Close => self.extensions.close_notification(extension, id),
        }
        self.update_notices();
        true
    }
}
