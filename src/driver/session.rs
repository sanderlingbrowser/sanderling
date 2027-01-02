//! The browser of one session, which `sanderling --webdriver` starts and talks to.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::error::Error;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use crossbeam_channel::Sender;
use euclid::Scale;
use servo::{
    CreateNewWebViewRequest, DeviceIndependentIntRect, DeviceIntPoint, DeviceIntRect,
    DeviceIntSize, EmbedderControl, EventLoopWaker, GenericSender, InputEventId, InputEventResult,
    JSValue, NavigationRequest, ScreenGeometry, SimpleDialog, UrlRequest, WebDriverCommandMsg,
    WebDriverJSResult, WebDriverLoadStatus, WebDriverLoadStatusMessage, WebDriverScriptCommand, WebDriverUserPrompt, WebDriverUserPromptAction,
    WebView, WebViewBuilder, WebViewDelegate, WebViewId,
};
use webdriver_server::{Answer, Browser as Identity, Driver, start_options};
use winit::dpi::{LogicalSize, PhysicalSize};

use super::{Options, Question, Reply};
use crate::agent::{Clipboard, Front, Machine, Rules, Shown, Start, take_output};

/// A page could go on for ever.
const MOST_TABS: usize = 100;
/// How large the screen is said to be if there is no window.
const HIDDEN_SCREEN: (i32, i32) = (1920, 1080);
/// How long the browser gets to close itself once nobody asks for more.
const CLOSING_LIMIT: Duration = Duration::from_secs(4);

pub fn run_session(options: Options) -> Result<(), Box<dyn Error>> {
    let mut output = take_output()?;
    let mut lines = BufReader::new(std::io::stdin()).lines();
    let mut read = move || -> Option<Question> { serde_json::from_str(&lines.next()?.ok()?).ok() };
    // What this session is to be like has to be known before the engine starts.
    let first = read().ok_or("this option is only for the driver")?;
    let mut identity = Identity {
        name: sanderling::NAME.to_lowercase(),
        version: super::version().into(),
        accepts_insecure_certificates: false,
    };
    let wanted = match start_options(&first.body, &identity) {
        Ok(wanted) => wanted,
        Err(answer) => return Ok(write(&mut output, first.id, answer)?),
    };
    identity.accepts_insecure_certificates = wanted["acceptInsecureCerts"] == true;
    let show = options.show || wanted["sanderling:options"]["show"] == true;
    let front = Front::open(show, options.left_monitor)?;
    let waker = front.waker();
    let machine = Start {
        front,
        // The site has to be seen as it is.
        allow_ads: true,
        rules: Rules {
            allows_files: options.allow_files,
            may_lead_back: true,
        },
        skips_animations: false,
        ignores_certificates: identity.accepts_insecure_certificates,
        kept_pages: 1,
    }
    .run()?;

    let is_over = Arc::new(AtomicBool::new(false));
    let end = {
        let (is_over, waker) = (is_over.clone(), waker.clone());
        move || {
            is_over.store(true, Ordering::Relaxed);
            waker.wake();
        }
    };
    // One thread reads, so that the end is noticed while a command runs.
    let (questions, asked) = mpsc::channel();
    let end_of_input = end.clone();
    std::thread::Builder::new().name("Questions".into()).spawn(move || {
        while let Some(question) = read() {
            let _ = questions.send(question);
        }
        end_of_input();
        std::thread::sleep(CLOSING_LIMIT);
        std::process::exit(0);
    })?;
    let (sender, commands) = crossbeam_channel::unbounded();
    let mut driver = Driver::new(sender, waker.clone_box(), identity);
    let is_working = machine.is_working.clone();
    let crash = Arc::new(Mutex::new(None));
    let crashed = crash.clone();
    std::thread::Builder::new().name("WebDriver".into()).spawn(move || {
        for question in std::iter::once(first).chain(asked) {
            is_working.store(true, Ordering::Relaxed);
            let mut answer = driver.answer(&question.method, &question.path, &question.body);
            let reason = crashed.lock().ok().and_then(|crash| crash.clone());
            if let Some((page, reason)) = reason
                && answer.status != 200
                && driver.page() == Some(page)
            {
                answer = Answer::unknown(&format!("the page has crashed: {reason}"));
            }
            is_working.store(false, Ordering::Relaxed);
            // The session also ends with its last window, or if it did not start.
            if write(&mut output, question.id, answer).is_err() || !driver.has_session() {
                break;
            }
        }
        end();
    })?;

    let pages = Rc::new(Pages {
        scale: Cell::new(machine.scale),
        machine,
        clipboard: Rc::default(),
        allows_files: options.allow_files,
        open: RefCell::default(),
        leaving: RefCell::default(),
        selected: Cell::default(),
        place: Cell::default(),
        dialogs: RefCell::default(),
        inputs: RefCell::default(),
        interrupt: RefCell::default(),
        loads: RefCell::default(),
        chosen_files: RefCell::default(),
        is_frame_ready: Cell::default(),
        crash,
    });
    pages.open();
    while !is_over.load(Ordering::Relaxed) {
        let is_closed = pages.machine.turn(Duration::from_secs(1), &*pages);
        while let Ok(command) = commands.try_recv() {
            pages.obey(command);
        }
        // Not while Servo is in the middle of something.
        let leaving = pages.leaving.take();
        drop(leaving);
        pages.machine.draw(&*pages);
        if is_closed {
            break;
        }
    }
    let open = pages.open.take();
    drop(open);
    pages.dialogs.take();
    pages.machine.proxy_script.take();
    Ok(())
}

fn write(output: &mut impl Write, id: u64, answer: Answer) -> std::io::Result<()> {
    let Answer { status, body } = answer;
    let mut line = serde_json::to_vec(&Reply { id, status, body })?;
    line.push(b'\n');
    output.write_all(&line)?;
    output.flush()
}

struct Pages {
    machine: Machine,
    scale: Cell<f32>,
    clipboard: Rc<Clipboard>,
    allows_files: bool,
    /// In the order in which they were opened.
    open: RefCell<Vec<WebView>>,
    /// Those that have closed.
    leaving: RefCell<Vec<WebView>>,
    /// The page that is in front.
    selected: Cell<Option<WebViewId>>,
    /// Where the window is said to be.
    place: Cell<(i32, i32)>,
    /// What pages have asked and nobody has answered.
    dialogs: RefCell<HashMap<WebViewId, Vec<SimpleDialog>>>,
    /// Who waits until a page has handled an input.
    inputs: RefCell<HashMap<InputEventId, Sender<()>>>,
    /// Who is told how far a page has loaded.
    loads: RefCell<HashMap<WebViewId, GenericSender<WebDriverLoadStatusMessage>>>,
    /// Who waits for the result of a script. A dialog stops the script, so it answers.
    interrupt: RefCell<Option<GenericSender<WebDriverJSResult>>>,
    /// What a file field gets that is about to ask. The page does not decide on this.
    chosen_files: RefCell<Option<Vec<PathBuf>>>,
    is_frame_ready: Cell<bool>,
    /// The last page that has crashed, and why.
    crash: Arc<Mutex<Option<(WebViewId, String)>>>,
}

impl Shown for Pages {
    const WHO: &str = "a test program";

    fn page(&self) -> Option<WebView> {
        self.find(self.selected.get()?)
    }

    fn is_frame_ready(&self) -> &Cell<bool> {
        &self.is_frame_ready
    }

    fn scale(&self) -> f32 {
        self.scale.get()
    }

    fn set_scale(&self, scale: f32) {
        self.scale.set(scale);
        for page in self.open.borrow().iter() {
            page.set_hidpi_scale_factor(Scale::new(scale));
        }
    }
}

impl Pages {
    fn open(self: &Rc<Self>) -> WebView {
        let builder = WebViewBuilder::new(&self.machine.servo, self.machine.context.clone());
        let page = self.add(builder);
        // WebDriver leaves the page in front where it is, except for the first one.
        if self.selected.get().is_none() {
            self.select(&page);
        }
        page
    }

    fn add(self: &Rc<Self>, builder: WebViewBuilder) -> WebView {
        let page = builder
            .hidpi_scale_factor(Scale::new(self.scale.get()))
            .delegate(Rc::new(Delegate(self.clone())))
            .clipboard_delegate(self.clipboard.clone())
            .build();
        self.open.borrow_mut().push(page.clone());
        page
    }

    fn select(&self, page: &WebView) {
        self.selected.set(Some(page.id()));
        for other in self.open.borrow().iter().filter(|other| other.id() != page.id()) {
            other.hide();
        }
        page.show();
        page.set_focused(true);
        self.is_frame_ready.set(true);
    }

    fn close(&self, id: WebViewId) {
        self.dialogs.borrow_mut().remove(&id);
        self.loads.borrow_mut().remove(&id);
        // Such as a click that closes the window.
        self.leave_waiting();
        let closed: Vec<_> = self.open.borrow_mut().extract_if(.., |page| page.id() == id).collect();
        self.leaving.borrow_mut().extend(closed);
        self.machine.requests.page_closed(id);
        if self.selected.get() == Some(id) {
            self.selected.set(None);
            let last = self.open.borrow().last().cloned();
            if let Some(page) = last {
                self.select(&page);
            }
        }
    }

    /// Lets go of whoever waits for a script or for an input, because the page does not go on.
    fn leave_waiting(&self) {
        if let Some(sender) = self.interrupt.take() {
            let _ = sender.send(Ok(JSValue::Null));
        }
        for (_, sender) in self.inputs.borrow_mut().drain() {
            let _ = sender.send(());
        }
    }

    fn find(&self, id: WebViewId) -> Option<WebView> {
        self.open.borrow().iter().find(|page| page.id() == id).cloned()
    }

    fn rect(&self) -> DeviceIndependentIntRect {
        let size = |length: u32| (length as f32 / self.scale.get()).round() as i32;
        let whole = self.machine.context.size();
        let (width, height) = (size(whole.width), size(whole.height));
        DeviceIndependentIntRect::from_origin_and_size(
            self.place.get().into(),
            (width, height).into(),
        )
    }

    fn resize(&self, width: i32, height: i32) {
        let (width, height) = (width.clamp(1, 16_384) as u32, height.clamp(1, 16_384) as u32);
        match &self.machine.front {
            // The pages follow once the window has its size.
            Front::Window(window) => {
                let _ = window.window.request_inner_size(LogicalSize::new(width, height));
            }
            Front::Hidden(_) => {
                for page in self.open.borrow().iter() {
                    page.resize(PhysicalSize::new(width, height));
                }
                self.is_frame_ready.set(true);
            }
        }
    }

    fn obey(self: &Rc<Self>, command: WebDriverCommandMsg) {
        use WebDriverCommandMsg as Message;
        // Answers may come too late for whoever asked, which is no harm.
        match command {
            Message::GetWindowRect(_, sender) => {
                let _ = sender.send(self.rect());
            }
            Message::GetViewportSize(_, sender) => {
                let _ = sender.send(self.rect().size().to_f32());
            }
            Message::SetWindowRect(_, rect, sender) => {
                self.place.set((rect.min.x, rect.min.y));
                self.resize(rect.width(), rect.height());
                let _ = sender.send(self.rect());
            }
            Message::MaximizeWebView(_, sender) => {
                match &self.machine.front {
                    Front::Window(window) => window.window.set_maximized(true),
                    Front::Hidden(_) => {
                        self.place.set((0, 0));
                        self.resize(HIDDEN_SCREEN.0, HIDDEN_SCREEN.1);
                    }
                }
                let _ = sender.send(self.rect());
            }
            Message::LoadUrl(id, url) => {
                self.machine.requests.choose(&url);
                if let Ok(mut crash) = self.crash.lock() {
                    crash.take();
                }
                if let Some(page) = self.find(id) {
                    page.load_request(UrlRequest::new(url));
                }
            }
            Message::Refresh(id) => {
                if let Some(page) = self.find(id) {
                    page.reload();
                }
            }
            Message::GoBack(id) => {
                if let Some(page) = self.find(id) {
                    page.go_back(1);
                }
            }
            Message::GoForward(id) => {
                if let Some(page) = self.find(id) {
                    page.go_forward(1);
                }
            }
            Message::InputEvent(id, event, sender) => {
                if let Some(page) = self.find(id) {
                    let event = page.notify_input_event(event);
                    if let Some(sender) = sender {
                        self.inputs.borrow_mut().insert(event, sender);
                    }
                }
            }
            Message::TakeScreenshot(id, rect, sender) => {
                let crash = self.crash.lock().ok().and_then(|crash| crash.clone());
                if let Some(page) = self.find(id)
                    && crash.is_none_or(|(crashed, _)| crashed != id)
                {
                    if self.selected.get() != Some(id) {
                        self.select(&page);
                    }
                    page.take_screenshot(rect.map(|rect| rect.to_box2d().into()), move |result| {
                        let _ = sender.send(result);
                    });
                }
            }
            Message::NewWindow(_, sender) => {
                let _ = sender.send(self.open().id());
            }
            Message::CloseWebView(id, sender) => {
                self.close(id);
                let _ = sender.send(());
            }
            Message::SelectWebViewForInteraction(id) => {
                if let Some(page) = self.find(id) {
                    self.select(&page);
                }
            }
            Message::GetWebViewSelectedForInteraction(sender) => {
                let _ = sender.send(self.selected.get());
            }
            Message::GetAllWebViews(sender) => {
                let _ = sender.send(self.open.borrow().iter().map(WebView::id).collect());
            }
            Message::IsWebViewOpen(id, sender) => {
                let _ = sender.send(self.find(id).is_some());
            }
            Message::CurrentUserPrompt(id, sender) => {
                let dialogs = self.dialogs.borrow();
                let dialog = dialogs.get(&id).and_then(|dialogs| dialogs.last());
                let _ = sender.send(dialog.map(|dialog| match dialog {
                    SimpleDialog::Alert(_) => WebDriverUserPrompt::Alert,
                    SimpleDialog::Confirm(_) => WebDriverUserPrompt::Confirm,
                    SimpleDialog::Prompt(_) => WebDriverUserPrompt::Prompt,
                }));
            }
            Message::HandleUserPrompt(id, action, sender) => {
                let dialog = match action {
                    WebDriverUserPromptAction::Ignore => {
                        let dialogs = self.dialogs.borrow();
                        let dialog = dialogs.get(&id).and_then(|dialogs| dialogs.last());
                        let _ = sender.send(dialog.map(|dialog| dialog.message().into()).ok_or(()));
                        return;
                    }
                    _ => self.dialogs.borrow_mut().get_mut(&id).and_then(Vec::pop),
                };
                let Some(dialog) = dialog else {
                    let _ = sender.send(Err(()));
                    return;
                };
                let message = dialog.message().to_owned();
                match action {
                    WebDriverUserPromptAction::Accept => dialog.confirm(),
                    _ => dialog.dismiss(),
                }
                let _ = sender.send(Ok(message));
            }
            Message::GetAlertText(id, sender) => {
                let dialogs = self.dialogs.borrow();
                let dialog = dialogs.get(&id).and_then(|dialogs| dialogs.last());
                let _ = sender.send(dialog.map(|dialog| dialog.message().to_owned()).ok_or(()));
            }
            Message::SendAlertText(id, text) => {
                let mut dialogs = self.dialogs.borrow_mut();
                let dialog = dialogs.get_mut(&id).and_then(|dialogs| dialogs.last_mut());
                if let Some(SimpleDialog::Prompt(dialog)) = dialog {
                    dialog.set_current_value(&text);
                }
            }
            Message::ResetAllCookies(sender) => {
                let manager = self.machine.servo.site_data_manager();
                manager.clear_cookies(Some(Box::new(move || {
                    let _ = sender.send(());
                })));
            }
            Message::ScriptCommand(_, ref script) => {
                // A script does not run before the page's question is answered, so it would not end.
                let asks = self.selected.get().is_some_and(|page| {
                    self.dialogs.borrow().get(&page).is_some_and(|dialogs| !dialogs.is_empty())
                });
                if let (true, WebDriverScriptCommand::ExecuteScriptWithCallback(_, sender)) =
                    (asks, script)
                {
                    let _ = sender.send(Ok(JSValue::Null));
                    return;
                }
                self.interrupt.replace(match script {
                    WebDriverScriptCommand::ExecuteScriptWithCallback(_, sender) => {
                        Some(sender.clone())
                    }
                    _ => None,
                });
                self.chosen_files.replace(match script {
                    WebDriverScriptCommand::WillSendKeys(_, text, ..) if self.allows_files => {
                        Some(text.split('\n').map(PathBuf::from).collect())
                    }
                    _ => None,
                });
                self.machine.servo.execute_webdriver_command(command);
            }
            Message::Shutdown => {}
            Message::AddLoadStatusSender(id, ref sender) => {
                self.loads.borrow_mut().insert(id, sender.clone());
                self.machine.servo.execute_webdriver_command(command);
            }
            Message::IsBrowsingContextOpen(..)
            | Message::IsNavigationInProgress(..)
            | Message::RemoveLoadStatusSender(..)
            | Message::FocusBrowsingContext(..)
            | Message::IsDrawn(..)
            | Message::GetCookies(..)
            | Message::SetCookie(..)
            | Message::DeleteCookies(..) => {
                self.machine.servo.execute_webdriver_command(command);
            }
        }
    }
}

/// Keeps the pages from holding on to themselves through the engine.
struct Delegate(Rc<Pages>);

impl WebViewDelegate for Delegate {
    fn screen_geometry(&self, _: WebView) -> Option<ScreenGeometry> {
        let size = self.0.machine.context.size();
        let size = DeviceIntSize::new(size.width as i32, size.height as i32);
        let (x, y) = self.0.place.get();
        let screen = match &self.0.machine.front {
            Front::Window(_) => size,
            Front::Hidden(_) => {
                let length = |length: i32| (length as f32 * self.0.scale.get()).round() as i32;
                DeviceIntSize::new(
                    length(HIDDEN_SCREEN.0).max(size.width),
                    length(HIDDEN_SCREEN.1).max(size.height),
                )
            }
        };
        Some(ScreenGeometry {
            size: screen,
            available_size: screen,
            window_rect: DeviceIntRect::from_origin_and_size(DeviceIntPoint::new(x, y), size),
        })
    }

    fn notify_new_frame_ready(&self, page: WebView) {
        if self.0.selected.get() == Some(page.id()) {
            self.0.is_frame_ready.set(true);
        }
    }

    fn notify_closed(&self, page: WebView) {
        self.0.close(page.id());
    }

    fn notify_crashed(&self, page: WebView, reason: String, _: Option<String>) {
        eprintln!("sanderling: a page has crashed: {reason}");
        if let Ok(mut crash) = self.0.crash.lock() {
            crash.replace((page.id(), reason));
        }
        self.0.leave_waiting();
    }

    fn notify_input_event_handled(&self, _: WebView, id: InputEventId, _: InputEventResult) {
        if let Some(sender) = self.0.inputs.borrow_mut().remove(&id) {
            let _ = sender.send(());
        }
    }

    fn request_navigation(&self, _: WebView, request: NavigationRequest) {
        if self.0.machine.requests.is_forbidden(&request.url) {
            request.deny();
        } else {
            request.allow();
        }
    }

    fn request_create_new(&self, _: WebView, request: CreateNewWebViewRequest) {
        if self.0.open.borrow().len() >= MOST_TABS {
            return;
        }
        let page = self.0.add(request.builder(self.0.machine.context.clone()));
        // In front, as it is for people. The program goes on with the page that it was on.
        self.0.select(&page);
    }

    fn request_resize_to(&self, _: WebView, size: DeviceIntSize) {
        self.0.resize(size.width, size.height);
    }

    fn show_embedder_control(&self, page: WebView, control: EmbedderControl) {
        match control {
            EmbedderControl::SimpleDialog(dialog) => {
                let mut dialogs = self.0.dialogs.borrow_mut();
                dialogs.entry(page.id()).or_default().push(dialog);
                // The page does not go on loading before it is answered.
                if let Some(sender) = self.0.loads.borrow().get(&page.id()) {
                    let _ = sender.send(WebDriverLoadStatusMessage {
                        webview_id: page.id(),
                        status: WebDriverLoadStatus::Blocked,
                    });
                }
                // Neither the script nor the click that led to it ends before it is answered.
                self.0.leave_waiting();
            }
            EmbedderControl::FilePicker(mut picker) => match self.0.chosen_files.take() {
                Some(files) => {
                    picker.select(&files);
                    picker.submit();
                }
                None => picker.dismiss(),
            },
            _ => {}
        }
    }
}
