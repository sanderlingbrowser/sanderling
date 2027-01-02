//! Sanderling's engine with the settings of the browser, but without windows, extensions and the ad
//! blocker, driven over WebDriver by the web platform tests. See README.md.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::error::Error;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender};
use servo::{
    ClipboardDelegate, ClipboardWriteRequest, CreateNewWebViewRequest, DeviceIndependentIntRect, DeviceIntPoint,
    DeviceIntRect, DeviceIntSize, EmbedderControl, EventLoopWaker, GenericSender, InputEventId,
    InputEventResult, JSValue, NavigationRequest, NewWindowTypeHint, Notification,
    NotificationEvent, NotificationId, Opts, PermissionFeature, PermissionRequest, PrefValue,
    Preferences, RenderingContext, ScreenGeometry, Servo, ServoBuilder, ServoDelegate,
    SimpleDialog, SoftwareRenderingContext, StringRequest, UrlRequest, WebDriverCommandMsg,
    WebDriverJSResult, WebDriverScriptCommand, WebDriverUserPrompt, WebDriverUserPromptAction,
    WebView, WebViewBuilder, WebViewDelegate, WebViewId,
};
use servo_url::ImmutableOrigin;

const USAGE: &str = "usage: sanderling-wpt --webdriver=PORT [--certificate-path FILE] \
                     [--host-file FILE] [--processes] [--pref NAME]...";

/// The size that the tests are written for.
const SIZE: (u32, u32) = (800, 600);

fn main() -> Result<(), Box<dyn Error>> {
    servo_allocator::save_memory();
    let mut arguments = std::env::args().skip(1).peekable();
    if arguments
        .peek()
        .is_some_and(|first| first == "--content-process")
    {
        let token = arguments.nth(1).ok_or(USAGE)?;
        sanderling::crashes::remember();
        servo::run_content_process(token, sanderling::crashes::last);
        return Ok(());
    }

    let mut port = None;
    // Preferences to switch on, for things that the browser does not have on yet.
    let mut switched_on = Vec::new();
    let mut options = Opts {
        temporary_storage: true,
        // As in the browser: an error in one page does not end the others.
        hard_fail: false,
        ..Opts::default()
    };
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--certificate-path" => options.certificate_path = arguments.next(),
            "--host-file" => options.host_file = arguments.next().map(PathBuf::from),
            "--processes" => options.multiprocess = true,
            "--pref" => {
                let name = arguments.next().filter(|name| Preferences::exists(name));
                switched_on.push(name.ok_or("there is no such preference")?);
            }
            _ => {
                let given = argument.strip_prefix("--webdriver=").ok_or(USAGE)?;
                port = Some(given.parse()?);
            }
        }
    }
    let port = port.ok_or(USAGE)?;

    // Without its server nobody can reach this program any more, so the runner has to start another.
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        hook(info);
        if std::thread::current()
            .name()
            .is_some_and(|name| name.to_lowercase().starts_with("webdriver"))
        {
            std::process::exit(1);
        }
    }));

    let signal = Arc::new(Signal::default());
    let (width, height) = SIZE;
    let context = SoftwareRenderingContext::new((width, height).into())
        .map_err(|error| format!("could not set up drawing: {error:?}"))?;
    let mut preferences = Preferences {
        // The tests go to hundreds of pages in one tab.
        session_history_max_length: 0,
        // Colored edges come and go with what is behind a text, and two pages that should look
        // the same would not. Other browsers are tested without them too.
        gfx_subpixel_text_antialiasing_enabled: false,
        // As in the browser. It costs nothing until a test asks for the role of an element.
        accessibility_enabled: true,
        ..sanderling::engine::preferences(true)
    };
    for name in switched_on {
        preferences.set_value(&name, PrefValue::Bool(true));
    }
    let servo = ServoBuilder::default()
        .opts(options)
        .preferences(preferences.clone())
        .event_loop_waker(signal.clone_box())
        .build();
    if std::env::var_os("RUST_LOG").is_some() {
        servo.setup_logging();
    }
    let notifications = Rc::new(Notifications::default());
    servo.set_delegate(Rc::new(ForWorkers(notifications.clone())));
    let (sender, commands) = crossbeam_channel::unbounded();
    webdriver_server::start_server(port, sender, signal.clone_box(), preferences);
    let browser = Rc::new(Browser {
        servo,
        context: Rc::new(context),
        clipboard: Rc::default(),
        pages: RefCell::default(),
        selected: Cell::default(),
        dialogs: RefCell::default(),
        notifications,
        inputs: RefCell::default(),
        interrupt: RefCell::default(),
        is_frame_ready: Cell::default(),
    });
    browser.open();
    browser.run(&signal, &commands);
    Ok(())
}

/// Wakes the main thread.
#[derive(Default)]
struct Signal {
    is_set: Mutex<bool>,
    changed: Condvar,
}

impl Signal {
    fn wait(&self) {
        let is_set = self.is_set.lock().unwrap();
        let (mut is_set, _) = self
            .changed
            .wait_timeout_while(is_set, Duration::from_secs(1), |is_set| !*is_set)
            .unwrap();
        *is_set = false;
    }
}

#[derive(Clone)]
struct Waker(Arc<Signal>);

trait CloneBox {
    fn clone_box(&self) -> Box<dyn EventLoopWaker>;
}

impl CloneBox for Arc<Signal> {
    fn clone_box(&self) -> Box<dyn EventLoopWaker> {
        Box::new(Waker(self.clone()))
    }
}

impl EventLoopWaker for Waker {
    fn clone_box(&self) -> Box<dyn EventLoopWaker> {
        Box::new(self.clone())
    }

    fn wake(&self) {
        *self.0.is_set.lock().unwrap() = true;
        self.0.changed.notify_one();
    }
}

struct Browser {
    servo: Servo,
    context: Rc<SoftwareRenderingContext>,
    clipboard: Rc<Clipboard>,
    /// In the order in which they were opened.
    pages: RefCell<Vec<WebView>>,
    /// The page that is in front.
    selected: Cell<Option<WebViewId>>,
    /// What pages have asked and nobody has answered.
    dialogs: RefCell<HashMap<WebViewId, Vec<SimpleDialog>>>,
    notifications: Rc<Notifications>,
    /// Who waits until a page has handled an input.
    inputs: RefCell<HashMap<InputEventId, Sender<()>>>,
    /// Who waits for the result of a script. A dialog stops the script, so it answers.
    interrupt: RefCell<Option<GenericSender<WebDriverJSResult>>>,
    is_frame_ready: Cell<bool>,
}

impl Browser {
    fn run(self: &Rc<Self>, signal: &Signal, commands: &Receiver<WebDriverCommandMsg>) {
        loop {
            signal.wait();
            self.servo.spin_event_loop();
            while let Ok(command) = commands.try_recv() {
                if matches!(command, WebDriverCommandMsg::Shutdown) {
                    self.pages.borrow_mut().clear();
                    return;
                }
                self.obey(command);
            }
            if self.is_frame_ready.take()
                && let Some(page) = self.front()
            {
                page.paint();
                self.context.present();
            }
        }
    }

    fn open(self: &Rc<Self>) -> WebView {
        let builder = WebViewBuilder::new(&self.servo, self.context.clone());
        self.add(builder, false)
    }

    fn add(self: &Rc<Self>, builder: WebViewBuilder, by_page: bool) -> WebView {
        let page = builder
            .delegate(Rc::new(Delegate(self.clone())))
            .clipboard_delegate(self.clipboard.clone())
            .build();
        self.pages.borrow_mut().push(page.clone());
        if by_page {
            // A window of its own: the page that opened it stays in sight.
            self.selected.set(Some(page.id()));
            page.show();
            page.set_focused(true);
        } else {
            self.select(&page);
        }
        page
    }

    fn select(&self, page: &WebView) {
        self.selected.set(Some(page.id()));
        // The mouse would otherwise go to the page that was in front before.
        for other in self
            .pages
            .borrow()
            .iter()
            .filter(|other| other.id() != page.id())
        {
            other.hide();
        }
        page.show();
        page.set_focused(true);
    }

    fn close(&self, id: WebViewId) {
        self.dialogs.borrow_mut().remove(&id);
        let closed: Vec<_> = self
            .pages
            .borrow_mut()
            .extract_if(.., |page| page.id() == id)
            .collect();
        drop(closed);
        if self.selected.get() == Some(id) {
            self.selected.set(None);
            let last = self.pages.borrow().last().cloned();
            if let Some(page) = last {
                self.select(&page);
            }
        }
    }

    fn page(&self, id: WebViewId) -> Option<WebView> {
        self.pages
            .borrow()
            .iter()
            .find(|page| page.id() == id)
            .cloned()
    }

    fn front(&self) -> Option<WebView> {
        self.page(self.selected.get()?)
    }

    fn rect(&self) -> DeviceIndependentIntRect {
        let size = self.context.size();
        DeviceIndependentIntRect::from_size((size.width as i32, size.height as i32).into())
    }

    fn obey(self: &Rc<Self>, command: WebDriverCommandMsg) {
        use WebDriverCommandMsg as Message;
        match command {
            Message::GetWindowRect(_, sender) => {
                let _ = sender.send(self.rect());
            }
            Message::GetViewportSize(_, sender) => {
                let _ = sender.send(self.rect().size().to_f32());
            }
            Message::SetWindowRect(id, rect, sender) => {
                if let Some(page) = self.page(id) {
                    let (width, height) = (rect.width().max(1), rect.height().max(1));
                    page.resize((width as u32, height as u32).into());
                }
                let _ = sender.send(self.rect());
            }
            Message::MaximizeWebView(_, sender) => {
                let _ = sender.send(self.rect());
            }
            Message::LoadUrl(id, url) => {
                if let Some(page) = self.page(id) {
                    page.load_request(UrlRequest::new(url));
                }
            }
            Message::Refresh(id) => {
                if let Some(page) = self.page(id) {
                    page.reload();
                }
            }
            Message::GoBack(id) => {
                if let Some(page) = self.page(id) {
                    page.go_back(1);
                }
            }
            Message::GoForward(id) => {
                if let Some(page) = self.page(id) {
                    page.go_forward(1);
                }
            }
            Message::InputEvent(id, event, sender) => {
                if let Some(page) = self.page(id) {
                    let event = page.notify_input_event(event);
                    if let Some(sender) = sender {
                        self.inputs.borrow_mut().insert(event, sender);
                    }
                }
            }
            Message::TakeScreenshot(id, rect, sender) => {
                if let Some(page) = self.page(id) {
                    self.select(&page);
                    page.take_screenshot(rect.map(|rect| rect.to_box2d().into()), move |result| {
                        let _ = sender.send(result);
                    });
                }
            }
            Message::NewWindow(_kind, sender) => {
                let _: NewWindowTypeHint = _kind;
                let _ = sender.send(self.open().id());
            }
            Message::CloseWebView(id, sender) => {
                self.close(id);
                let _ = sender.send(());
            }
            Message::SelectWebViewForInteraction(id) => {
                if let Some(page) = self.page(id) {
                    self.select(&page);
                }
            }
            Message::GetWebViewSelectedForInteraction(sender) => {
                let _ = sender.send(self.selected.get());
            }
            Message::GetAllWebViews(sender) => {
                let _ = sender.send(self.pages.borrow().iter().map(WebView::id).collect());
            }
            Message::IsWebViewOpen(id, sender) => {
                let _ = sender.send(self.page(id).is_some());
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
                    WebDriverUserPromptAction::Ignore => None,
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
                if let Some(SimpleDialog::Prompt(dialog)) =
                    dialogs.get_mut(&id).and_then(|dialogs| dialogs.last_mut())
                {
                    dialog.set_current_value(&text);
                }
            }
            Message::ResetAllCookies(sender) => {
                self.servo
                    .site_data_manager()
                    .clear_cookies(Some(Box::new(move || {
                        let _ = sender.send(());
                    })));
            }
            Message::ScriptCommand(_, ref script) => {
                self.interrupt.replace(match script {
                    WebDriverScriptCommand::ExecuteScriptWithCallback(_, sender) => {
                        Some(sender.clone())
                    }
                    _ => None,
                });
                self.servo.execute_webdriver_command(command);
            }
            Message::Shutdown => {}
            Message::IsBrowsingContextOpen(..)
            | Message::IsNavigationInProgress(..)
            | Message::AddLoadStatusSender(..)
            | Message::RemoveLoadStatusSender(..)
            | Message::FocusBrowsingContext(..)
            | Message::IsDrawn(..)
            | Message::GetCookies(..)
            | Message::SetCookie(..)
            | Message::DeleteCookies(..) => self.servo.execute_webdriver_command(command),
        }
    }
}

/// Keeps the browser and its pages from holding on to each other through the engine.
struct Delegate(Rc<Browser>);

impl WebViewDelegate for Delegate {
    fn screen_geometry(&self, _: WebView) -> Option<ScreenGeometry> {
        let size = self.0.context.size();
        let size = DeviceIntSize::new(size.width as i32, size.height as i32);
        Some(ScreenGeometry {
            size,
            available_size: size,
            window_rect: DeviceIntRect::from_origin_and_size(DeviceIntPoint::zero(), size),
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

    fn notify_crashed(&self, _: WebView, reason: String, backtrace: Option<String>) {
        // The test runner looks for these words.
        println!("PROCESS-CRASH: {reason}\n{}", backtrace.unwrap_or_default());
    }

    fn notify_input_event_handled(&self, _: WebView, id: InputEventId, _: InputEventResult) {
        if let Some(sender) = self.0.inputs.borrow_mut().remove(&id) {
            let _ = sender.send(());
        }
    }

    fn request_navigation(&self, _: WebView, request: NavigationRequest) {
        request.allow();
    }

    fn request_create_new(&self, _: WebView, request: CreateNewWebViewRequest) {
        self.0.add(request.builder(self.0.context.clone()), true);
    }

    fn request_permission(&self, _: WebView, request: PermissionRequest) {
        if matches!(request.feature(), PermissionFeature::Notifications) && allows_notifications() {
            request.allow();
        } else {
            request.deny();
        }
    }

    fn site_permission(
        &self,
        _: WebView,
        _: ImmutableOrigin,
        feature: PermissionFeature,
    ) -> Option<bool> {
        Some(matches!(feature, PermissionFeature::Notifications) && allows_notifications())
    }

    fn show_notification(&self, _: WebView, notification: Notification) {
        self.0.notifications.show(notification);
    }

    fn close_notification(&self, _: WebView, notification: NotificationId) {
        self.0.notifications.close(notification);
    }

    fn request_resize_to(&self, page: WebView, size: DeviceIntSize) {
        let (width, height) = (size.width.max(1), size.height.max(1));
        page.resize((width as u32, height as u32).into());
    }

    fn show_embedder_control(&self, page: WebView, control: EmbedderControl) {
        match control {
            EmbedderControl::SimpleDialog(dialog) => {
                let mut dialogs = self.0.dialogs.borrow_mut();
                dialogs.entry(page.id()).or_default().push(dialog);
                if let Some(sender) = self.0.interrupt.take() {
                    let _ = sender.send(Ok(JSValue::Null));
                }
            }
            EmbedderControl::FilePicker(picker) => picker.dismiss(),
            _ => {}
        }
    }
}

/// Nobody sees them. Tests ask for the permission through WebDriver, which has no such command here,
/// so this is for the whole run: `SANDERLING_WPT_NOTIFICATIONS=1`.
fn allows_notifications() -> bool {
    std::env::var_os("SANDERLING_WPT_NOTIFICATIONS").is_some()
}

#[derive(Default)]
struct Notifications(RefCell<HashMap<NotificationId, Notification>>);

impl Notifications {
    fn show(&self, notification: Notification) {
        if !allows_notifications() {
            let _ = notification.events.send(NotificationEvent::Refused);
            return;
        }
        let same = (self.0.borrow().values())
            .find(|old| {
                !old.info.tag.is_empty()
                    && old.info.tag == notification.info.tag
                    && old.origin == notification.origin
            })
            .map(|old| old.info.id);
        if let Some(same) = same {
            self.close(same);
        }
        let _ = notification.events.send(NotificationEvent::Shown);
        self.0
            .borrow_mut()
            .insert(notification.info.id, notification);
    }

    fn close(&self, id: NotificationId) {
        if let Some(notification) = self.0.borrow_mut().remove(&id) {
            let _ = notification
                .events
                .send(NotificationEvent::Closed { by_user: false });
        }
    }
}

/// For service workers.
struct ForWorkers(Rc<Notifications>);

impl ServoDelegate for ForWorkers {
    fn show_notification(&self, notification: Notification) {
        self.0.show(notification);
    }

    fn close_notification(&self, notification: NotificationId) {
        self.0.close(notification);
    }

    fn site_permission(&self, _: ImmutableOrigin, feature: PermissionFeature) -> Option<bool> {
        Some(matches!(feature, PermissionFeature::Notifications) && allows_notifications())
    }
}

#[derive(Default)]
struct Clipboard {
    text: RefCell<String>,
    html: RefCell<Option<String>>,
}

impl ClipboardDelegate for Clipboard {
    fn clear(&self, _: WebView) {
        self.text.borrow_mut().clear();
        *self.html.borrow_mut() = None;
    }

    fn get_text(&self, _: WebView, request: StringRequest) {
        request.success(self.text.borrow().clone());
    }

    fn get_html(&self, _: WebView, request: StringRequest) {
        if let Some(html) = self.html.borrow().clone() {
            request.success(html);
        }
    }

    fn set_text(&self, _: WebView, text: String) {
        *self.text.borrow_mut() = text;
        *self.html.borrow_mut() = None;
    }

    fn set_contents(&self, _: WebView, request: ClipboardWriteRequest) {
        *self.text.borrow_mut() = request.text().unwrap_or_default().to_owned();
        *self.html.borrow_mut() = request.html().map(str::to_owned);
        request.done();
    }
}
