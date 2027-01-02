//! The tabs of an agent, and the scripts in their pages that read and use them.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::{Rc, Weak};
use std::sync::Arc;

use embedder_traits::capture::{CaptureKind, CaptureWish};
use euclid::Scale;
use serde::Deserialize;
use serde_json::{Value, json};
use sanderling::pop_ups::Gate;
use servo::user_contents::UserScriptWorld;
use servo::{
    CaptureDevicesRequest, CaptureRequest, ClipboardDelegate, CreateNewWebViewRequest, EmbedderControl, GenericCallback, InputEventId, InputEventResult,
    LoadStatus, NavigationRequest, OutsideLink, PermissionRequest, RenderingContext, Servo, SimpleDialog,
    StringRequest, UserContentManager, UserScript, WebView, WebViewBuilder, WebViewDelegate,
    WebViewId, WorldDocumentId, WorldMessage,
};
use servo_url::ImmutableOrigin;
use url::Url;

use super::requests::{self, Requests};
use crate::capture::{self, Captures};
use super::window::Shown;

/// The name of the world that `page.js` runs in.
const WORLD: &str = "agent";
/// A page could go on for ever.
const MOST_TABS: usize = 20;
const MOST_NOTES: usize = 10;

pub struct Tab {
    pub webview: WebView,
    pub is_loading: bool,
    /// Why there is no page, if it has crashed.
    pub crash: Option<String>,
    /// Only made up cameras and such, in tests.
    captures: Captures,
}

/// A page or a frame with `page.js` in it.
struct Document {
    webview: WebViewId,
    is_top_level: bool,
    /// Answering this gives the script something to do.
    waiting: Option<StringRequest>,
    commands: VecDeque<(u64, String)>,
    /// Those that it has been given and not answered.
    running: Vec<(u64, String)>,
}

/// From `page.js`.
#[derive(Deserialize)]
struct Message {
    id: Option<u64>,
    value: Option<Value>,
    next: Option<u64>,
    /// Whether the script does not wait for more with this message.
    #[serde(default, rename = "isLate")]
    is_late: bool,
    /// Whether the script has just started.
    #[serde(default, rename = "isFirst")]
    is_first: bool,
}

/// Something that the agent should hear of. What the page has written of it is kept apart.
pub struct Note {
    pub text: String,
    pub page_text: Option<String>,
}

pub struct Pages {
    this: Weak<Self>,
    servo: Servo,
    context: Rc<dyn RenderingContext>,
    content: Rc<UserContentManager>,
    clipboard: Rc<Clipboard>,
    requests: Arc<Requests>,
    scale: Cell<f32>,

    pub tabs: RefCell<Vec<Tab>>,
    pub active: Cell<usize>,
    documents: RefCell<HashMap<WorldDocumentId, Document>>,
    answers: RefCell<HashMap<u64, Value>>,
    last_command: Cell<u64>,
    /// The number that the next element gets. Each is given only once, so that an old one can never
    /// stand for something else.
    pub next_element: Cell<u64>,

    /// What the agent should hear of with the next answer.
    pub notes: RefCell<Vec<Note>>,
    /// What to answer when a page asks something. None is to cancel.
    pub dialog_answer: RefCell<Option<String>>,
    /// What the agent last did on the active page.
    pub gate: RefCell<Gate>,
    pub handled_inputs: Cell<usize>,
    pub is_frame_ready: Cell<bool>,
    /// Pages that have closed. They are dropped once Servo is not in the middle of something.
    leaving: RefCell<Vec<WebView>>,
}

impl Pages {
    pub fn new(
        servo: Servo,
        context: Rc<dyn RenderingContext>,
        requests: Arc<Requests>,
        scale: f32,
    ) -> Rc<Self> {
        let content = Rc::new(UserContentManager::new(&servo));
        let world = UserScriptWorld {
            name: WORLD.into(),
            prelude: Arc::default(),
            in_page: false,
        };
        // It has no filter, so it runs in every page and every frame. It is not the prelude, which
        // runs once in each world: a tab that starts empty keeps its world for the page that follows.
        content.add_script(Rc::new(
            UserScript::new(include_str!("page.js").into(), None).in_world(world),
        ));
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            servo,
            context,
            content,
            clipboard: Rc::default(),
            requests,
            scale: Cell::new(scale),
            tabs: RefCell::default(),
            active: Cell::default(),
            documents: RefCell::default(),
            answers: RefCell::default(),
            last_command: Cell::default(),
            next_element: Cell::new(1),
            notes: RefCell::default(),
            dialog_answer: RefCell::default(),
            gate: RefCell::default(),
            handled_inputs: Cell::default(),
            is_frame_ready: Cell::default(),
            leaving: RefCell::default(),
        })
    }

    // Tabs

    pub fn page(&self) -> Option<WebView> {
        let tabs = self.tabs.borrow();
        tabs.get(self.active.get()).map(|tab| tab.webview.clone())
    }

    pub fn index(&self, webview: WebViewId) -> Option<usize> {
        let tabs = self.tabs.borrow();
        tabs.iter().position(|tab| tab.webview.id() == webview)
    }

    fn prepare(&self, builder: WebViewBuilder) -> WebViewBuilder {
        let builder = builder
            .hidpi_scale_factor(Scale::new(self.scale.get()))
            .user_content_manager(self.content.clone())
            .clipboard_delegate(self.clipboard.clone());
        match self.this.upgrade() {
            Some(this) => builder.delegate(this),
            None => builder,
        }
    }

    pub fn open(&self, url: Url) {
        let builder = WebViewBuilder::new(&self.servo, self.context.clone());
        self.add(self.prepare(builder).url(url).build());
    }

    fn add(&self, webview: WebView) {
        let before = self.page();
        let index = self.tabs.borrow().len();
        self.tabs.borrow_mut().push(Tab {
            webview,
            is_loading: true,
            crash: None,
            captures: Captures::default(),
        });
        self.show(before, index);
    }

    pub fn activate(&self, index: usize) {
        if index != self.active.get() && index < self.tabs.borrow().len() {
            self.show(self.page(), index);
        }
    }

    fn show(&self, before: Option<WebView>, index: usize) {
        self.active.set(index);
        self.gate.borrow_mut().clear();
        if let Some(before) = before {
            before.set_focused(false);
            before.hide();
        }
        if let Some(page) = self.page() {
            page.show();
            page.set_focused(true);
        }
        self.is_frame_ready.set(true);
    }

    pub fn close(&self, index: usize) {
        if index >= self.tabs.borrow().len() {
            return;
        }
        let webview = self.tabs.borrow_mut().remove(index).webview;
        let id = webview.id();
        webview.hide();
        self.requests.page_closed(id);
        capture::forget_watchers(id);
        self.documents
            .borrow_mut()
            .retain(|_, document| document.webview != id);
        self.leaving.borrow_mut().push(webview);
        let active = self.active.get();
        let count = self.tabs.borrow().len();
        if index < active {
            self.active.set(active - 1);
        } else if index == active && count > 0 {
            self.show(None, active.min(count - 1));
        }
    }

    pub fn close_all(&self) {
        self.documents.borrow_mut().clear();
        self.tabs.borrow_mut().clear();
        self.clean_up();
    }

    /// Lets go of closed pages. Not to be called while Servo is running a delegate.
    pub fn clean_up(&self) {
        let leaving = self.leaving.take();
        drop(leaving);
    }

    pub fn set_scale(&self, scale: f32) {
        self.scale.set(scale);
        for tab in self.tabs.borrow().iter() {
            tab.webview.set_hidpi_scale_factor(Scale::new(scale));
        }
    }

    pub fn scale(&self) -> f32 {
        self.scale.get()
    }

    /// An event was sent to the active page.
    pub fn note_input(&self, id: InputEventId, is_down: bool) {
        let mut gate = self.gate.borrow_mut();
        if is_down {
            gate.pressed(id, None);
        } else {
            gate.released(id);
        }
    }

    fn is_active(&self, webview: &WebView) -> bool {
        self.page().is_some_and(|page| page.id() == webview.id())
    }

    fn note(&self, text: String) {
        self.add_note(Note { text, page_text: None });
    }

    /// Notes something with words of the page in it.
    fn quote(&self, text: String, page_text: String) {
        self.add_note(Note { text, page_text: Some(page_text) });
    }

    fn add_note(&self, note: Note) {
        let mut notes = self.notes.borrow_mut();
        if notes.len() < MOST_NOTES {
            notes.push(note);
        }
    }

    fn update(&self, webview: WebViewId, change: impl FnOnce(&mut Tab)) {
        if let Some(index) = self.index(webview) {
            change(&mut self.tabs.borrow_mut()[index]);
        }
    }

    // Documents

    pub fn document(&self, webview: WebViewId) -> Option<WorldDocumentId> {
        let documents = self.documents.borrow();
        let mut found = documents
            .iter()
            .filter(|(_, document)| document.webview == webview && document.is_top_level);
        found.next().map(|(id, _)| *id)
    }

    pub fn documents(&self, webview: WebViewId) -> Vec<WorldDocumentId> {
        let documents = self.documents.borrow();
        let found = documents
            .iter()
            .filter(|(_, document)| document.webview == webview);
        found.map(|(id, _)| *id).collect()
    }

    pub fn webview_of(&self, document: WorldDocumentId) -> Option<WebViewId> {
        let documents = self.documents.borrow();
        documents.get(&document).map(|document| document.webview)
    }

    pub fn is_open(&self, document: WorldDocumentId) -> bool {
        self.documents.borrow().contains_key(&document)
    }

    /// Forgets the documents of a tab that is about to go elsewhere.
    pub fn forget(&self, webview: WebViewId) {
        self.documents
            .borrow_mut()
            .retain(|_, document| document.webview != webview);
    }

    /// Gives a document something to do. Returns None if it is gone, and otherwise the number that
    /// `take_answer` has the answer for.
    pub fn send(&self, document: WorldDocumentId, command: &str, options: Value) -> Option<u64> {
        let mut documents = self.documents.borrow_mut();
        let document = documents.get_mut(&document)?;
        let id = self.last_command.get() + 1;
        self.last_command.set(id);
        let mut message = json!({ "id": id, "command": command, "next": self.next_element.get() });
        if let (Value::Object(message), Value::Object(options)) = (&mut message, options) {
            message.extend(options);
        }
        document.commands.push_back((id, message.to_string()));
        document.go_on();
        Some(id)
    }

    pub fn take_answer(&self, id: u64) -> Option<Value> {
        self.answers.borrow_mut().remove(&id)
    }

    pub fn forget_answers(&self) {
        self.answers.borrow_mut().clear();
    }
}

impl Document {
    fn go_on(&mut self) {
        if self.waiting.is_some()
            && let Some(command) = self.commands.pop_front()
            && let Some(waiting) = self.waiting.take()
        {
            waiting.success(command.1.clone());
            self.running.push(command);
        }
    }

    /// A tab that starts empty is the same document for the page that follows. What it was asked
    /// before that may be lost, so the page is asked again.
    fn start_again(&mut self) {
        for command in self.running.drain(..).rev() {
            self.commands.push_front(command);
        }
    }
}

impl Shown for Pages {
    const WHO: &str = "an AI agent";

    fn page(&self) -> Option<WebView> {
        self.page()
    }

    fn is_frame_ready(&self) -> &Cell<bool> {
        &self.is_frame_ready
    }

    fn scale(&self) -> f32 {
        self.scale()
    }

    fn set_scale(&self, scale: f32) {
        self.set_scale(scale);
    }

    fn note_input(&self, id: InputEventId, is_down: bool) {
        self.note_input(id, is_down);
    }
}

impl WebViewDelegate for Pages {
    fn handle_world_message(
        &self,
        webview: WebView,
        message: WorldMessage,
        request: StringRequest,
    ) {
        let Ok(content) = serde_json::from_str::<Message>(&message.body) else {
            return request.failure("not understood".into());
        };
        if let Some(next) = content.next {
            self.next_element.set(self.next_element.get().max(next));
        }
        if let (Some(id), Some(value)) = (content.id, content.value) {
            self.answers.borrow_mut().insert(id, value);
            if let Some(document) = self.documents.borrow_mut().get_mut(&message.document) {
                document.running.retain(|(running, _)| *running != id);
            }
        }
        if content.is_late {
            return request.success(String::new());
        }
        if self.index(webview.id()).is_none() {
            return;
        }
        let mut documents = self.documents.borrow_mut();
        if !documents.contains_key(&message.document) {
            if !content.is_first {
                // The page has been left. It can go on for a moment after the next one has started,
                // and must not take its place.
                return;
            }
            if message.is_top_level {
                documents.retain(|_, document| document.webview != webview.id());
            }
        }
        let document = documents.entry(message.document).or_insert(Document {
            webview: webview.id(),
            is_top_level: message.is_top_level,
            waiting: None,
            commands: VecDeque::new(),
            running: Vec::new(),
        });
        if content.is_first {
            document.start_again();
        }
        document.waiting = Some(request);
        document.go_on();
    }

    fn notify_new_frame_ready(&self, webview: WebView) {
        if self.page().is_some_and(|page| page.id() == webview.id()) {
            self.is_frame_ready.set(true);
        }
    }

    fn notify_load_status_changed(&self, webview: WebView, status: LoadStatus) {
        self.update(webview.id(), |tab| {
            tab.is_loading = status == LoadStatus::Started;
        });
    }

    fn notify_page_changed(&self, webview: WebView) {
        if self.is_active(&webview) {
            self.gate.borrow_mut().clear();
        }
        capture::forget_watchers(webview.id());
        self.update(webview.id(), |tab| tab.captures = Captures::default());
    }

    fn notify_input_event_handled(&self, _: WebView, id: InputEventId, _: InputEventResult) {
        self.gate.borrow_mut().handled(id);
        self.handled_inputs.set(self.handled_inputs.get() + 1);
    }

    fn notify_closed(&self, webview: WebView) {
        if let Some(index) = self.index(webview.id()) {
            self.close(index);
            self.note("The page closed its tab.".into());
        }
    }

    fn notify_crashed(&self, webview: WebView, reason: String, _: Option<String>) {
        self.forget(webview.id());
        self.update(webview.id(), |tab| {
            tab.is_loading = false;
            tab.crash = Some(reason);
            tab.captures = Captures::default();
        });
    }

    fn request_navigation(&self, _: WebView, request: NavigationRequest) {
        if requests::is_forbidden(&request.url) {
            self.quote(
                "The page wanted to go to an address that agents may not open:".into(),
                request.url.to_string(),
            );
            request.deny();
        } else {
            request.allow();
        }
    }

    /// Agents have the browser and not the computer.
    fn request_outside_link(&self, _: WebView, link: OutsideLink) {
        self.quote(
            "The page wanted to open another app on this computer, which agents cannot do. The \
             address starts with:"
                .into(),
            format!("{}:", link.url.scheme()),
        );
    }

    fn request_create_new(&self, parent: WebView, request: CreateNewWebViewRequest) {
        if self.tabs.borrow().len() >= MOST_TABS {
            return;
        }
        let url = request.url.as_ref();
        if !self.is_active(&parent)
            || !(self.gate.borrow_mut()).opens(url, request.has_activation)
        {
            match url {
                Some(url) => self.quote("A pop-up was blocked. It was for:".into(), url.to_string()),
                None => self.note("A pop-up was blocked.".into()),
            }
            return;
        }
        self.add(
            self.prepare(request.builder(self.context.clone()))
                .build(),
        );
        self.note(format!(
            "This opened in a new tab, number {}.",
            self.tabs.borrow().len()
        ));
    }

    fn request_permission(&self, _: WebView, request: PermissionRequest) {
        request.deny();
    }

    /// There is nobody to ask. Tests have cameras that are made up.
    fn request_capture(&self, webview: WebView, request: CaptureRequest) {
        if !capture::answers_itself() {
            return self.note("The page asked for a camera, a microphone or the screen. Agents have none.".into());
        }
        if matches!(request.wish, CaptureWish::Devices { .. }) {
            // Until the tab closes, which is enough for tests.
            self.servo.set_capturing(webview.id(), &request.origin, true);
        }
        let url = webview.url();
        self.update(webview.id(), |tab| {
            capture::answer_alone(&mut tab.captures, url.as_ref(), request);
        });
    }

    fn request_capture_devices(&self, webview: WebView, request: CaptureDevicesRequest) {
        if capture::answers_itself() {
            capture::list_devices(webview.id(), request, |_| true);
        }
    }

    fn watch_capture_devices(&self, webview: WebView, on_change: GenericCallback<()>) {
        if capture::answers_itself() && self.index(webview.id()).is_some() {
            capture::watch(webview.id(), on_change);
        }
    }

    fn capture_permission(&self, _: WebView, origin: ImmutableOrigin, _: CaptureKind) -> Option<bool> {
        Some(capture::answers_itself() && origin.is_potentially_trustworthy())
    }

    fn show_embedder_control(&self, _: WebView, control: EmbedderControl) {
        match control {
            // The script of the page stands still until there is an answer.
            EmbedderControl::SimpleDialog(dialog) => self.answer(dialog),
            EmbedderControl::FilePicker(picker) => {
                picker.dismiss();
                self.note("The page asked for a file. Files cannot be uploaded.".into());
            }
            // Lists are chosen from with `fill`, and the rest is for people.
            _ => {}
        }
    }
}

impl Pages {
    fn answer(&self, dialog: SimpleDialog) {
        let message: String = dialog.message().chars().take(500).collect();
        let answer = self.dialog_answer.borrow().clone();
        const HOW: &str = "To agree, do the same again with `dialog` set to \"accept\".";
        match (dialog, answer) {
            (SimpleDialog::Alert(dialog), _) => {
                dialog.confirm();
                self.quote("The page showed a message:".into(), message);
            }
            (SimpleDialog::Confirm(dialog), None) => {
                dialog.dismiss();
                self.quote(format!("The page asked something, which was cancelled. {HOW} It asked:"), message);
            }
            (SimpleDialog::Confirm(dialog), Some(_)) => {
                dialog.confirm();
                self.quote("The page asked something, which was accepted:".into(), message);
            }
            (SimpleDialog::Prompt(dialog), None) => {
                dialog.dismiss();
                self.quote(
                    format!("The page asked for a text, which was cancelled. {HOW} Any other value of `dialog` is the text. It asked:"),
                    message,
                );
            }
            (SimpleDialog::Prompt(mut dialog), Some(answer)) => {
                if answer != "accept" {
                    dialog.set_current_value(&answer);
                }
                dialog.confirm();
                self.quote("The page asked for a text, and got one:".into(), message);
            }
        }
    }
}

/// What pages copy, which stays among them. The real one holds what the person has copied.
#[derive(Default)]
pub struct Clipboard {
    text: RefCell<String>,
}

impl ClipboardDelegate for Clipboard {
    fn clear(&self, _: WebView) {
        self.text.borrow_mut().clear();
    }

    fn get_text(&self, _: WebView, request: StringRequest) {
        request.success(self.text.borrow().clone());
    }

    fn set_text(&self, _: WebView, text: String) {
        *self.text.borrow_mut() = text;
    }
}
