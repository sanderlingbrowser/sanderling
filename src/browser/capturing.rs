//! What extensions record: the user chooses it, sees it, and can stop it. And the pictures of tabs.

use std::rc::Rc;
use std::time::Duration;

use bytes::Bytes;
use sanderling::extensions::Notification;
use sanderling_media::capture::{self, Shot, Surface};
use servo::{DeviceIntPoint, DeviceIntRect, DeviceIntSize, RenderingContext};
use winit::event::{ElementState, KeyEvent};
use winit::keyboard::{Key, NamedKey};

use super::Browser;
use super::extension_panels::QUESTION;
use crate::capture_dialog::{CaptureDialog, Wish};

/// What the notification about a recording is called, with its number after it. There is no way to
/// close one while it goes on.
pub(super) const CAPTURE: &str = crate::notices::FIXED;
/// Reading a picture takes a few milliseconds, and recordings have no more than 30 a second.
const SHORTEST: Duration = Duration::from_millis(25);

impl Browser {
    /// Opens or closes the window for choosing, as the extensions have it.
    pub(super) fn update_capture_dialog(&mut self) {
        let is_current = self.shared.windows.current() == self.id;
        let question = self.extensions.capture_question().filter(|_| is_current);
        let is_same = match (&self.capture_dialog, &question) {
            (Some(dialog), Some((id, _))) => dialog.id == *id,
            (None, None) => true,
            _ => false,
        };
        if is_same {
            return;
        }
        self.capture_dialog = question.map(|(id, name)| {
            let choices = self.extensions.capture_choices(id);
            let (context, room) = (self.context.clone(), self.room());
            CaptureDialog::new(id, &name, choices, context, &mut self.fonts, room)
        });
        self.window.request_redraw();
    }

    pub(super) fn use_capture_dialog(&mut self, wish: Wish) {
        self.window.request_redraw();
        let Some(id) = self.capture_dialog.as_ref().map(|dialog| dialog.id) else {
            return;
        };
        let choice = match wish {
            Wish::Nothing => return,
            // A click or a key right after it has appeared was meant for something else.
            _ if !self.extensions.is_question_calm(id) => return,
            Wish::Cancel => None,
            Wish::Share(choice) => Some(choice),
        };
        self.capture_dialog = None;
        self.extensions.answer_capture(id, choice);
    }

    /// Returns whether the dialog has taken the key.
    pub(super) fn capture_dialog_key(&mut self, event: &KeyEvent) -> bool {
        let Some(dialog) = &mut self.capture_dialog else {
            return false;
        };
        if event.state != ElementState::Pressed {
            return true;
        }
        let wish = match event.logical_key {
            Key::Named(NamedKey::Escape) => Wish::Cancel,
            Key::Named(NamedKey::Enter) if !event.repeat => {
                if !self.extensions.is_question_calm(dialog.id) {
                    return true;
                }
                dialog.share()
            }
            Key::Named(key @ (NamedKey::ArrowDown | NamedKey::ArrowUp)) => {
                dialog.step(key == NamedKey::ArrowDown);
                Wish::Nothing
            }
            _ => Wish::Nothing,
        };
        self.use_capture_dialog(wish);
        true
    }

    /// What is recorded outside of the tabs, which show it themselves.
    pub(super) fn capture_notices(&self) -> impl Iterator<Item = Rc<Notification>> {
        let captures = self.extensions.screen_captures().into_iter();
        captures.map(|(id, extension, surface, name)| {
            let what = match surface {
                Surface::Screen => "your screen".into(),
                _ => format!("the window “{name}”"),
            };
            Rc::new(Notification {
                extension_id: QUESTION.into(),
                id: format!("{CAPTURE}{id}"),
                source: "Sanderling".into(),
                title: format!("“{extension}” can see {what}"),
                message: String::new(),
                context: String::new(),
                icon: None,
                progress: None,
                buttons: vec!["Stop sharing".into()],
            })
        })
    }

    /// Call this right after the page was painted.
    pub(super) fn show_to_captures(&mut self) {
        let Some(page) = self.tabs.page().filter(|page| capture::is_seen(page.id())) else {
            return;
        };
        if self.last_shot.is_some_and(|at| at.elapsed() < SHORTEST) {
            // The last one of a movement must not be missing.
            return self.window.request_redraw();
        }
        self.last_shot = Some(std::time::Instant::now());
        let area = self.tabs.area();
        let size = area.size();
        let size = DeviceIntSize::new(size.width as i32, size.height as i32);
        let whole = DeviceIntRect::from_origin_and_size(DeviceIntPoint::zero(), size);
        let Some(image) = area.read_to_image(whole) else {
            return;
        };
        let (width, height) = image.dimensions();
        let mut data = image.into_raw();
        for pixel in data.chunks_exact_mut(4) {
            pixel.swap(0, 2);
            pixel[3] = 255;
        }
        capture::show(page.id(), Shot { width, height, data: Bytes::from(data) });
    }
}
