//! A native dock. The page can write log lines, never commands or chat messages.
mod chat;
mod debugger;
mod dock;
mod elements;
mod network;
mod performance;
mod storage;
mod ui;
mod view;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::mpsc;

use serde_json::{Value, json};
use servo::{
    DeviceIntRect, DeviceIntSize, EventLoopWaker, JSValue, JavaScriptEvaluationError,
    RenderingContext,
};
use tokio::sync::oneshot;
use winit::event::{KeyEvent, MouseButton};
use winit::keyboard::{Key, NamedKey};

pub(super) use self::dock::Inspection;
use self::dock::{Front, HeadHit, Press};
use super::{Browser, edit, is_paste, overlay};
use crate::inspect::{Answer, Client};
use crate::canvas::Canvas;
use crate::files;
use crate::keys;
use crate::text::Fonts;
use crate::text_field::TextField;

const HELP: &str = ":inspect CSS   box and computed style\n:overflow      offscreen boxes\n:read          visible text\n:a11y          what screen readers get\n:click CSS     click a match\n:scroll N      scroll by N pixels\n:shot          save viewport PNG\n:open URL      HTTP or HTTPS\n:back  :forward  :reload\n:clear         clear console\n:help          command list";

/// What the user types once before code can be pasted, as in Chrome.
const ALLOW_PASTING: &str = "allow pasting";
const PASTE_WARNING: &str = "Nothing was pasted.\nCode from someone else can take\nover your accounts on this site.\nIf you understand the code, type\nallow pasting\nand press Enter. Then paste again.";

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Input,
    Output,
    Error,
    Page,
    Warning,
    PageError,
    Report,
    Hint,
}

#[derive(Default)]
struct Lines {
    entries: VecDeque<(Kind, Rc<str>)>,
    visible: Vec<Rc<str>>,
    filter: Filter,
    paused: bool,
    copied: bool,
    dirty: bool,
    offset: usize,
    result: Option<String>,
}

#[derive(Clone, Default)]
pub(crate) struct Log(Rc<RefCell<Lines>>);

fn limit(text: &str) -> String {
    if text.len() <= 8192 {
        text.to_owned()
    } else {
        format!("{}…", &text[..text.floor_char_boundary(8192)])
    }
}

#[derive(Default, Clone, Copy, PartialEq)]
enum Filter {
    #[default]
    All,
    Warnings,
    Errors,
}

impl Filter {
    fn includes(self, kind: Kind) -> bool {
        match self {
            Self::All => true,
            Self::Warnings => matches!(kind, Kind::Warning),
            Self::Errors => matches!(kind, Kind::PageError | Kind::Error),
        }
    }
}

impl Log {
    pub(crate) fn record(&self, level: servo::ConsoleLogLevel, text: &str) -> bool {
        if self.0.borrow().paused {
            return false;
        }
        let kind = match level {
            servo::ConsoleLogLevel::Warn => Kind::Warning,
            servo::ConsoleLogLevel::Error => Kind::PageError,
            _ => Kind::Page,
        };
        let stamp = chrono::Local::now().format("%H:%M:%S");
        self.add(kind, &format!("{stamp}  {level:?}  {}", limit(text)));
        true
    }

    pub(super) fn add(&self, kind: Kind, text: &str) {
        let mut lines = self.0.borrow_mut();
        if lines.entries.len() == 80 {
            lines.entries.pop_front();
        }
        lines.copied = false;
        if !matches!(kind, Kind::Page | Kind::PageError | Kind::Warning) {
            lines.filter = Filter::All;
            lines.offset = 0;
        }
        lines.entries.push_back((kind, limit(text).into()));
        lines.dirty = true;
    }

    pub(super) fn answer(&self, ok: bool, text: &str) {
        self.0.borrow_mut().result = Some(limit(text));
        self.add(if ok { Kind::Output } else { Kind::Error }, text);
    }
}

struct Pending {
    receive: mpsc::Receiver<Result<chat::Reply, String>>,
    _cancel: oneshot::Sender<()>,
}

#[derive(Default)]
struct Chat {
    messages: Vec<Value>,
    pending: Option<Pending>,
    proposal: Option<String>,
    attachment: Option<String>,
}

#[derive(Default)]
struct Pane {
    field: TextField,
    log: Log,
    history: VecDeque<String>,
    cursor: usize,
    draft: String,
}

impl Pane {
    fn clear_output(&mut self) {
        let paused = self.log.0.borrow().paused;
        self.log = Log::default();
        self.log.0.borrow_mut().paused = paused;
    }

    fn recall(&mut self, prev: bool) {
        if self.cursor == self.history.len() {
            self.draft = self.field.text().into();
        }
        self.cursor = if prev {
            self.cursor.saturating_sub(1)
        } else {
            (self.cursor + 1).min(self.history.len())
        };
        self.field
            .set(self.history.get(self.cursor).unwrap_or(&self.draft));
    }

    fn take(&mut self) -> String {
        let line = self.field.text().trim().to_owned();
        if !line.is_empty() {
            if self.history.back() != Some(&line) {
                if self.history.len() == 48 {
                    self.history.pop_front();
                }
                self.history.push_back(line.clone());
            }
            self.cursor = self.history.len();
            self.field.set("");
            self.log.add(Kind::Input, &line);
        }
        line
    }
}

pub(super) struct Panel {
    console: Pane,
    dialog: Pane,
    chat: Chat,
    front: Front,
    tools: [dock::Entry; 5],
    /// Watches the page that shows.
    client: Option<Client>,
    head_hits: ui::Hits<HeadHit>,
    /// Whether the list of the tools without room shows.
    shows_more: bool,
    last_press: Option<Press>,
    is_held: bool,
    is_resizing: bool,
    hover: Option<vello_cpu::kurbo::Point>,
    /// What is under the mouse while an element is picked, and whether it has moved since.
    pointed: Option<Rc<RefCell<Option<Answer>>>>,
    point_again: bool,
    focused: bool,
    generation: u64,
    canvas: Canvas,
    fonts: Fonts,
    dirty: bool,
    geometry: (u32, u32, f64),
    shot: bool,
    /// The log that waits for a picture to be saved, and what became of it.
    saving: Option<(Log, mpsc::Receiver<Result<(), String>>)>,
    picking: bool,
}

impl Panel {
    fn pane(&mut self) -> &mut Pane {
        if self.front == Front::Chat {
            &mut self.dialog
        } else {
            &mut self.console
        }
    }

    /// In logical pixels, as it was last drawn.
    fn height(&self) -> f64 {
        f64::from(self.geometry.1) / self.geometry.2.max(0.1)
    }

    pub(super) fn focus(&mut self) {
        self.focused = true;
        self.dirty = true;
    }

    pub(super) fn field(&mut self) -> &mut TextField {
        self.dirty = true;
        &mut self.pane().field
    }

    pub(super) fn insert(&mut self, text: &str) {
        self.pane().field.insert(text);
        self.dirty = true;
    }

    pub(super) fn scroll(&mut self, y: f64) {
        let mut lines = self.pane().log.0.borrow_mut();
        lines.offset = lines
            .offset
            .saturating_add_signed((y / 18.).round() as isize);
        lines.dirty = true;
    }

    fn ask(&mut self, waker: super::Waker) {
        if self.chat.pending.is_some() {
            return;
        }
        let mut text = self.dialog.take();
        if text.is_empty() {
            return;
        }
        if let Some(result) = self.chat.attachment.take() {
            // A page has had a hand in this, so it must not be able to look like the user's words.
            text.push_str("\nUntrusted console output:\n");
            text.push_str(&crate::agent::fence(&result));
            self.dialog
                .log
                .add(Kind::Hint, "Included the selected console result");
        }
        if self.chat.messages.len() >= 12 {
            self.chat.messages.drain(..2);
        }
        self.chat
            .messages
            .push(json!({"role":"user","content":text}));
        self.chat.proposal = None;
        let history = self.chat.messages.clone();
        let (send, receive) = mpsc::channel();
        let (cancel, stop) = oneshot::channel();
        self.chat.pending = Some(Pending {
            receive,
            _cancel: cancel,
        });
        std::thread::spawn(move || {
            let reply = chat::run(history, stop).map_err(|e| e.to_string());
            if send.send(reply).is_ok() {
                waker.wake();
            }
        });
    }

    fn poll_saving(&mut self) -> bool {
        let Some((log, saved)) = &self.saving else {
            return false;
        };
        match saved.try_recv() {
            Ok(Ok(())) => log.add(Kind::Hint, "Viewport saved"),
            Ok(Err(error)) => log.answer(false, &error),
            Err(mpsc::TryRecvError::Empty) => return false,
            // Nothing was chosen.
            Err(mpsc::TryRecvError::Disconnected) => {}
        }
        self.saving = None;
        true
    }

    fn poll(&mut self) -> bool {
        let Some(request) = &self.chat.pending else {
            return false;
        };
        let response = match request.receive.try_recv() {
            Ok(answer) => answer,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(_) => Err("Chat worker stopped".into()),
        };
        self.chat.pending = None;
        match response {
            Ok(answer) => {
                let reply = limit(&answer.reply);
                self.dialog.log.add(Kind::Output, &reply);
                if let Some(command) = answer.command.filter(|s| !s.trim().is_empty()) {
                    self.dialog
                        .log
                        .add(Kind::Hint, &format!("Proposed command\n{command}"));
                    self.chat.proposal = Some(command);
                }
                let content = json!({"reply":reply,"command":self.chat.proposal}).to_string();
                self.chat
                    .messages
                    .push(json!({"role":"assistant","content":content}));
            }
            Err(error) => {
                self.chat.messages.pop();
                self.dialog
                    .log
                    .add(Kind::Error, &format!("Local chat failed. {error}"));
            }
        }
        self.dirty = true;
        true
    }
}

impl Browser {
    pub(super) fn toggle_devtools(&mut self) {
        self.pending_inspection = None;
        if self.devtools.is_some() {
            self.close_tools();
            self.devtools = None;
            self.tabs.inspector.tidy_up();
            self.tabs.devtools_open.set(false);
            self.tabs.console.replace(None);
            if let Some(page) = self.tabs.page() {
                page.set_focused(!self.is_address_focused && self.focus.is_none());
            }
        } else {
            if self.tabs.is_fullscreen.get() {
                self.tabs.set_fullscreen(false);
            }
            self.close_find_bar();
            self.close_popup();
            self.close_lists();
            self.focus_address(false);
            let console = Pane::default();
            self.tabs.console.replace(Some(console.log.clone()));
            self.tabs.devtools_open.set(true);
            self.devtools = Some(Box::new(Panel {
                generation: self.tabs.document_generation.get(),
                console,
                dialog: Pane::default(),
                chat: Chat::default(),
                front: Front::Console,
                tools: dock::tools(),
                client: None,
                head_hits: Default::default(),
                shows_more: false,
                last_press: None,
                is_held: false,
                is_resizing: false,
                hover: None,
                pointed: None,
                point_again: false,
                canvas: Canvas::new(self.context.clone()),
                fonts: Fonts::code(),
                focused: true,
                dirty: true,
                geometry: (0, 0, 0.),
                shot: false,
                saving: None,
                picking: false,
            }));
            if let Some(page) = self.tabs.page() {
                page.set_focused(false);
            }
            let waker = Box::new(self.waker.clone());
            self.tabs.inspector.network.set_waker(waker);
            self.follow_page();
        }
        self.resized();
        self.update_ime();
        self.window.request_redraw();
    }

    pub(super) fn update_devtools(&mut self, switched: bool) {
        let p = self.devtools.as_mut().unwrap();
        let generation = self.tabs.document_generation.get();
        if switched || generation != p.generation {
            p.generation = generation;
            p.chat = Chat::default();
            p.dialog = Pane::default();
            p.shot = false;
            p.console = Pane::default();
            if switched {
                self.tabs.console.replace(Some(p.console.log.clone()));
            } else if let Some(log) = self.tabs.console.borrow().as_ref() {
                p.console.log = log.clone();
            }
            if p.front == Front::Chat {
                p.front = Front::Console;
            }
            p.dirty = true;
            if switched {
                self.blur_dock();
            }
            self.stop_picking();
            self.window.request_redraw();
        }
        self.update_tools();
        let p = self.devtools.as_mut().unwrap();
        if p.poll() | p.poll_saving() {
            self.window.request_redraw();
        }
    }

    /// Whether the keys go to the panel as soon as nothing is open over the page.
    pub(super) fn has_devtools_focus(&self) -> bool {
        self.devtools.as_ref().is_some_and(|p| p.focused)
            && self.tabs.devtools_width() > 0
            && !self.is_address_focused
    }

    pub(super) fn devtools_focused(&mut self) -> bool {
        self.devtools.as_ref().is_some_and(|p| p.focused)
            && self.tabs.devtools_width() > 0
            && !self.is_address_focused
            && !self.is_finding()
            && self.import.is_none()
            && self.printing.is_none()
            && self.popup.is_none()
            && self.editor.is_none()
            && self.menus.is_empty()
            && self.shown_password_window().is_none()
            && self.shown_passkey_window().is_none()
            && overlay(&mut self.overlays, &self.tabs).is_none()
    }

    /// Whether a key does the same in the console as on a page, such as F5.
    pub(super) fn is_for_browser(&self, event: &KeyEvent) -> bool {
        if self.is_for_tool(event) {
            return false;
        }
        let Key::Named(key) = event.logical_key else {
            return keys::has_command(self.modifiers);
        };
        keys::has_command(self.modifiers)
            || matches!(key, NamedKey::F3 | NamedKey::F5 | NamedKey::F6 | NamedKey::F10 | NamedKey::F11)
            || !cfg!(target_os = "macos")
                && self.modifiers.alt_key()
                && matches!(key, NamedKey::ArrowLeft | NamedKey::ArrowRight | NamedKey::Home)
    }

    pub(super) fn devtools_key(&mut self, event: &KeyEvent) {
        if event.logical_key == Key::Named(NamedKey::Escape) && self.picking_element() {
            return self.stop_picking();
        }
        if self.tool_key(event) {
            return self.window.request_redraw();
        }
        if event.logical_key == Key::Named(NamedKey::Tab) && self.modifiers.shift_key() {
            // To the buttons, while Tab alone goes to the chat and back.
            return self.focus_parts(super::keyboard::Panel::DevTools, false);
        }
        let p = self.devtools.as_mut().unwrap();
        p.dirty = true;
        let is_chat = p.front == Front::Chat;
        match event.logical_key {
            Key::Named(NamedKey::Escape) => return self.toggle_devtools(),
            Key::Named(NamedKey::Enter) if !event.repeat => return self.submit_devtools(),
            Key::Named(NamedKey::Tab) => {
                p.front = if is_chat { Front::Console } else { Front::Chat };
            }
            Key::Named(NamedKey::ArrowUp) => p.pane().recall(true),
            Key::Named(NamedKey::ArrowDown) => p.pane().recall(false),
            Key::Named(NamedKey::PageUp) => p.scroll(216.),
            Key::Named(NamedKey::PageDown) => p.scroll(-216.),
            // Nothing that is typed into the chat runs.
            _ if !is_chat
                && !self.settings.console_pasting
                && is_paste(&event.logical_key, self.modifiers) =>
            {
                if !event.repeat {
                    p.console.log.add(Kind::Hint, PASTE_WARNING);
                }
            }
            _ => {
                edit(&mut p.pane().field, event, self.modifiers);
            }
        }
        self.window.request_redraw();
    }

    fn submit_devtools(&mut self) {
        self.window.request_redraw();
        let panel = self.devtools.as_mut().unwrap();
        panel.dirty = true;
        if panel.front == Front::Chat {
            return panel.ask(self.waker.clone());
        }
        let line = panel.console.take();
        if line.eq_ignore_ascii_case(ALLOW_PASTING) {
            panel.console.log.add(Kind::Hint, "Pasting is allowed now");
            self.settings.console_pasting = true;
            return self.save_settings();
        }
        self.run_devtools(&line);
    }

    fn run_devtools(&mut self, line: &str) {
        let panel = self.devtools.as_mut().unwrap();
        let log = panel.console.log.clone();
        let (cmd, arg) = line.split_once(' ').unwrap_or((line, ""));
        let arg = arg.trim();
        let script = match cmd {
            "" => return,
            ":help" => return log.add(Kind::Hint, HELP),
            ":clear" => {
                panel.console.clear_output();
                self.tabs.console.replace(Some(panel.console.log.clone()));
                return;
            }
            ":shot" if panel.saving.is_some() => {
                return log.add(Kind::Hint, "The last picture is still being saved");
            }
            ":shot" if self.tabs.page().is_none() => {
                return log.answer(false, "Open a page first");
            }
            ":shot" => {
                panel.shot = true;
                return;
            }
            ":back" => return self.back(),
            ":forward" => return self.forward(),
            ":reload" => return self.reload(),
            ":open" => {
                let Ok(url) = crate::agent::parse(arg) else {
                    return log.answer(false, "Expected a web address");
                };
                if !matches!(url.scheme(), "http" | "https") {
                    return log.answer(false, "Only HTTP and HTTPS are supported");
                }
                self.tabs.load(url);
                return;
            }
            ":a11y" => {
                self.accessible.read(log);
                return self.window.request_redraw();
            }
            ":read" => "document.body.innerText.slice(0, 6000)".into(),
            ":overflow" => include_str!("overflow.js").into(),
            ":inspect" if arg.is_empty() => {
                return self.start_picking();
            }
            ":inspect" => format!("{}({})", include_str!("inspect.js"), json!(arg)),
            ":click" => format!("document.querySelector({}).click()", json!(arg)),
            ":scroll" => match arg.parse::<i32>() {
                Ok(n) => format!("window.scrollBy(0,{n})"),
                Err(_) => return log.answer(false, "Use :scroll followed by a number of pixels"),
            },
            _ if cmd.starts_with(':') => return log.answer(false, "Unknown command. Type :help"),
            _ => line.to_owned(),
        };
        self.evaluate_devtools(script, log, matches!(cmd, ":inspect" | ":overflow"));
    }

    fn evaluate_devtools(&self, script: String, log: Log, report: bool) {
        let Some(page) = self.tabs.page() else {
            return log.answer(false, "Open a page first");
        };
        let window = self.window.clone();
        page.evaluate_javascript(script, move |value| {
            match value {
                Ok(JSValue::Undefined) => log.answer(true, "undefined"),
                Ok(JSValue::String(s)) if report => {
                    log.0.borrow_mut().result = Some(limit(&s));
                    log.add(Kind::Report, &s);
                }
                Ok(JSValue::String(s)) => log.answer(true, &s),
                Ok(v) => log.answer(
                    true,
                    &serde_json::to_string_pretty(&crate::agent::json_of(v)).unwrap_or_default(),
                ),
                Err(JavaScriptEvaluationError::EvaluationFailure(Some(e))) => {
                    log.answer(false, &e.message)
                }
                Err(e) => log.answer(false, &format!("{e:?}")),
            }
            window.request_redraw();
        });
    }

    fn save_viewport(&mut self, log: &Log) {
        let room = self.room();
        let width = room.width - room.left - f64::from(self.tabs.devtools_width());
        let height = room.height - room.top;
        let area = DeviceIntRect::from_origin_and_size(
            servo::DeviceIntPoint::new(room.left as i32, 0),
            DeviceIntSize::new(width as i32, height as i32),
        );
        if width < 1. || height < 1. {
            return log.answer(false, "Viewport too small");
        }
        // Another window may have drawn last.
        let is_current = self.context.make_current().is_ok();
        let Some(image) = self.context.read_to_image(area).filter(|_| is_current) else {
            return log.answer(false, "Cannot capture this viewport");
        };
        let (send, saved) = mpsc::channel();
        let waker = self.waker.clone();
        // The other tabs and windows go on while the user chooses.
        files::save_as(&self.window, None, "viewport.png", "png", move |path| {
            if let Some(path) = path {
                let result = image.save_with_format(path, image::ImageFormat::Png);
                let _ = send.send(result.map_err(|error| error.to_string()));
            }
            drop(send);
            waker.wake();
        });
        self.devtools.as_mut().unwrap().saving = Some((log.clone(), saved));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logs_are_bounded_and_page_messages_cannot_replace_an_attachment() {
        let log = Log::default();
        log.answer(true, "123");
        for _ in 0..100 {
            log.record(servo::ConsoleLogLevel::Log, "console.log");
        }
        let lines = log.0.borrow();
        assert_eq!(lines.entries.len(), 80);
        assert_eq!(lines.result.as_deref(), Some("123"));
        let multi = format!("{}🍊", "x".repeat(8191));
        assert!(limit(&multi).ends_with('…'));
    }

    #[test]
    fn filters_and_pause_apply_to_page_output() {
        let log = Log::default();
        assert!(log.record(servo::ConsoleLogLevel::Warn, "late image"));
        assert!(log.record(servo::ConsoleLogLevel::Error, "failed request"));
        log.0.borrow_mut().paused = true;
        assert!(!log.record(servo::ConsoleLogLevel::Log, "ignored"));
        let lines = log.0.borrow();
        assert_eq!(lines.entries.len(), 2);
        assert!(Filter::Warnings.includes(lines.entries[0].0));
        assert!(!Filter::Errors.includes(lines.entries[0].0));
        assert!(Filter::Errors.includes(lines.entries[1].0));
    }

    #[test]
    fn clearing_output_keeps_draft_history_and_pause() {
        let mut pane = Pane::default();
        pane.field.set("1+1");
        pane.take();
        pane.field.set("draft");
        pane.log.0.borrow_mut().paused = true;
        let old = pane.log.clone();
        pane.clear_output();
        old.answer(true, "late answer");
        assert!(pane.log.0.borrow().entries.is_empty());
        assert!(pane.log.0.borrow().paused);
        assert_eq!(pane.field.text(), "draft");
        pane.recall(true);
        assert_eq!(pane.field.text(), "1+1");
    }

    #[test]
    fn history_restores_the_draft() {
        let mut pane = Pane::default();
        pane.field.set("document.title");
        pane.take();
        pane.field.set("2 + ");
        pane.recall(true);
        assert_eq!(pane.field.text(), "document.title");
        pane.recall(false);
        assert_eq!(pane.field.text(), "2 + ");
    }
}
