//! What the browser shows for extensions besides popups: the menus of their buttons, and their
//! notifications.

use std::rc::Rc;

use sanderling::extensions::{MenuKind, Notification};
use serde_json::Value;
use servo::ContextMenuElementInformation;
use vello_cpu::kurbo::Rect;

use super::Browser;
use super::bookmark_bar::Choice;
use crate::menu::Row;
use crate::notices::Wish;

/// In place of an extension's id, for what the browser itself asks. No extension has it.
const QUESTION: &str = "";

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
        rows.push(Row::new("Options", options.map(Choice::OpenPage)));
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
            let answer = match wish {
                Wish::Button(index) => Some(index == 0),
                Wish::Close => Some(false),
                Wish::Nothing | Wish::Open => None,
            };
            if let (Some(answer), Ok(id)) = (answer, id.parse()) {
                self.extensions.answer_question(id, answer);
                self.update_notices();
            }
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
