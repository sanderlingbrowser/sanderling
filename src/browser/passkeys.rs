//! Pages that make or use a passkey. Windows asks the person, in a window of its own on top of ours.
//! On other systems it is ours, see `crate::passkey_window`.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(not(windows))]
use sanderling_authenticator::Asking;
use sanderling_passkeys::{Answer, Refusal};
#[cfg(windows)]
use sanderling_passkeys::Asking;
use servo::{EventLoopWaker, PasskeyRequest, WebViewId};
use winit::event::KeyEvent;
use winit::keyboard::{Key, NamedKey};

use super::{Browser, edit};
use crate::passkey_window::{PasskeyWindow, Wish};
use crate::tabs::PasskeyNews;

/// How long our window may take to be the active one again after that of Windows has closed.
const FOCUS_DELAY: Duration = Duration::from_secs(2);

#[derive(Default)]
pub(super) struct Passkeys {
    running: Option<Running>,
    /// A page has cancelled its question and asked another before Windows was done with the first.
    waiting: Option<(WebViewId, PasskeyRequest)>,
    /// When the last question was over.
    ended_at: Option<Instant>,
}

struct Running {
    page: WebViewId,
    request: PasskeyRequest,
    asking: Arc<Asking>,
    answer: Receiver<Result<Answer, Refusal>>,
    is_cancelled: bool,
    /// Ours, and the number of the question in it.
    window: Option<PasskeyWindow>,
    #[cfg(not(windows))]
    step: u64,
}

impl Running {
    fn cancel(&mut self) {
        if !self.is_cancelled {
            self.is_cancelled = true;
            self.window = None;
            self.asking.cancel();
        }
    }
}

impl Drop for Passkeys {
    /// The window of Windows must not stay without ours.
    fn drop(&mut self) {
        if let Some(running) = &mut self.running {
            running.cancel();
        }
    }
}

impl Browser {
    pub(super) fn update_passkeys(&mut self) {
        for news in self.tabs.passkey_news.take() {
            match news {
                PasskeyNews::Asked(page, request) => self.passkey_asked(page, request),
                PasskeyNews::Cancelled(page) => {
                    self.passkeys.waiting.take_if(|waiting| waiting.0 == page);
                    if let Some(running) = &mut self.passkeys.running
                        && running.page == page
                    {
                        running.cancel();
                    }
                }
            }
        }
        #[cfg(not(windows))]
        self.update_passkey_window();
        let shown = self.tabs.page().map(|page| page.id());
        let Some(running) = &mut self.passkeys.running else {
            return;
        };
        if Some(running.page) != shown {
            running.cancel();
        }
        let answer = match running.answer.try_recv() {
            Ok(answer) => answer,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(Refusal::Unknown),
        };
        if let Some(running) = self.passkeys.running.take() {
            if answer.is_err() && !running.is_cancelled {
                self.tabs.passkey_refused(running.page);
            }
            running.request.answer(answer);
            self.passkeys.ended_at = Some(Instant::now());
            // They may show those on this computer.
            self.shared.are_settings_stale.set(true);
            self.update_ime();
            self.window.request_redraw();
        }
        if let Some((page, request)) = self.passkeys.waiting.take() {
            self.ask_for_passkey(page, request);
        }
    }

    fn passkey_asked(&mut self, page: WebViewId, request: PasskeyRequest) {
        match &self.passkeys.running {
            None => self.ask_for_passkey(page, request),
            // The one that waited until now is refused.
            Some(running) if running.is_cancelled => {
                self.passkeys.waiting = Some((page, request));
            }
            Some(_) => request.answer(Err(Refusal::Operation)),
        }
    }

    /// Only for the page that the person looks at. Dropping the request refuses it.
    fn ask_for_passkey(&mut self, page: WebViewId, request: PasskeyRequest) {
        let is_shown = self.tabs.page().is_some_and(|shown| shown.id() == page);
        let ended_at = self.passkeys.ended_at;
        let is_active = self.window.has_focus()
            || ended_at.is_some_and(|ended_at| ended_at.elapsed() < FOCUS_DELAY);
        if !is_shown || !is_active || !self.tabs.may_ask_for_passkey(page, request.origin()) {
            return;
        }
        #[cfg(windows)]
        let asking = Asking::new();
        #[cfg(not(windows))]
        let asking = self.new_asking(request.request());
        let Some(asking) = asking else {
            request.answer(Err(Refusal::NotSupported));
            return;
        };
        let asking = Arc::new(asking);
        let (sender, answer) = channel();
        let (question, origin) = (request.request().clone(), request.origin().to_owned());
        let (asker, waker) = (asking.clone(), self.waker.clone());
        #[cfg(windows)]
        let ask = {
            let is_private = super::private::is_private();
            let Some(window) = handle(&self.window) else {
                return;
            };
            move || asker.ask(window, &question, &origin, is_private)
        };
        #[cfg(not(windows))]
        let ask = move || asker.ask(&question, &origin);
        thread::spawn(move || {
            // The window may have closed in the meantime.
            let _ = sender.send(ask());
            waker.wake();
        });
        self.passkeys.running = Some(Running {
            page,
            request,
            asking,
            answer,
            is_cancelled: false,
            window: None,
            #[cfg(not(windows))]
            step: 0,
        });
    }

    // Our own window

    pub(super) fn passkey_window(&mut self) -> Option<&mut PasskeyWindow> {
        let shown = self.tabs.page()?.id();
        let running = self.passkeys.running.as_mut();
        running.filter(|running| running.page == shown)?.window.as_mut()
    }

    pub(super) fn shown_passkey_window(&self) -> Option<&PasskeyWindow> {
        let shown = self.tabs.page()?.id();
        let running = self.passkeys.running.as_ref();
        running.filter(|running| running.page == shown)?.window.as_ref()
    }

    pub(super) fn arrange_passkey_window(&mut self) {
        let room = self.room();
        let running = self.passkeys.running.as_mut();
        if let Some(window) = running.and_then(|running| running.window.as_mut()) {
            window.arrange(&mut self.fonts, room);
        }
    }

    pub(super) fn draw_passkey_window(&mut self) {
        let shown = self.tabs.page().map(|page| page.id());
        if let Some(running) = &mut self.passkeys.running
            && Some(running.page) == shown
            && let Some(window) = &mut running.window
        {
            window.draw(&mut self.fonts, self.theme);
        }
    }

    pub(super) fn passkey_key(&mut self, event: &KeyEvent) {
        let (modifiers, room) = (self.modifiers, self.room());
        let running = self.passkeys.running.as_mut();
        let Some(window) = running.and_then(|running| running.window.as_mut()) else {
            return;
        };
        let wish = match &event.logical_key {
            Key::Named(NamedKey::Enter) if event.repeat => Wish::Nothing,
            Key::Named(NamedKey::Enter) => window.enter(),
            Key::Named(NamedKey::Escape) => Wish::Cancel,
            Key::Named(key @ (NamedKey::ArrowDown | NamedKey::ArrowUp)) if !window.has_field() => {
                window.step_row(*key == NamedKey::ArrowDown, &mut self.fonts, room);
                Wish::Nothing
            }
            _ => {
                if let Some(field) = window.field() {
                    edit(field, event, modifiers);
                }
                Wish::Nothing
            }
        };
        self.use_passkey_window(wish);
    }

    /// The mouse was pressed over a page that waits for a passkey.
    pub(super) fn press_on_passkey_window(&mut self) {
        if self.is_address_focused {
            self.focus_address(false);
        }
        let (select, cursor) = (self.modifiers.shift_key(), self.cursor);
        let running = self.passkeys.running.as_mut();
        let Some(window) = running.and_then(|running| running.window.as_mut()) else {
            return;
        };
        let wish = window.click(cursor, select, &mut self.fonts);
        self.use_passkey_window(wish);
    }

    fn use_passkey_window(&mut self, wish: Wish) {
        if let Some(running) = &mut self.passkeys.running {
            match wish {
                Wish::Nothing => {}
                // The page hears of it as soon as the other thread has stopped.
                Wish::Cancel => running.asking.cancel(),
                #[cfg(not(windows))]
                Wish::Reply(reply) => running.asking.answer(running.step, reply),
                #[cfg(windows)]
                Wish::Reply(_) => {}
            }
        }
        self.window.request_redraw();
    }
}

#[cfg(not(windows))]
mod own {
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::time::Duration;

    use sanderling_authenticator::{
        Asking, Outside, Passkey, Store, TUNNEL_PROTOCOL, Trouble, Tunnel, keeps_passkeys,
    };
    use sanderling_passkeys::Request;
    use servo::{Downloader, EventLoopWaker as _, Socket};
    use url::Url;

    use super::{Browser, PasskeyWindow};
    use crate::{browser, private};

    const FILE: &str = "passkeys.json";
    /// For the server to answer.
    const PATIENCE: Duration = Duration::from_secs(15);

    /// None in private windows, which keep nothing.
    fn file() -> Option<PathBuf> {
        let data = browser::data_folder().ok().filter(|_| !private::is_private())?;
        Some(data.join("profile").join(FILE))
    }

    /// Call this once, before pages ask.
    pub fn start() {
        sanderling_passkeys::set_own_device(|| file().is_some_and(|file| keeps_passkeys(&file)));
    }

    struct Around(Mutex<Downloader>);

    impl Outside for Around {
        fn tunnel(&self, address: &str) -> Option<Box<dyn Tunnel>> {
            let downloader = self.0.lock().ok()?.clone();
            let address = Url::parse(address).ok()?;
            let socket = downloader.connect(address, TUNNEL_PROTOCOL, PATIENCE)?;
            Some(Box::new(Line(socket)))
        }

        fn file(&self) -> Option<PathBuf> {
            file()
        }
    }

    struct Line(Socket);

    impl Tunnel for Line {
        fn send(&mut self, message: Vec<u8>) -> Result<(), Trouble> {
            self.0.send(message).map_err(|_| Trouble::Gone)
        }

        fn receive(&mut self, patience: Duration) -> Result<Option<Vec<u8>>, Trouble> {
            self.0.receive(patience).map_err(|_| Trouble::Gone)
        }
    }

    impl Browser {
        pub(super) fn new_asking(&self, request: &Request) -> Option<Asking> {
            let around = Around(Mutex::new(self.servo.network_manager().downloader()));
            let waker = self.waker.clone();
            Some(Asking::new(request, Box::new(around), Box::new(move || waker.wake())))
        }

        /// Shows the next question, if there is one.
        pub(super) fn update_passkey_window(&mut self) {
            let room = self.room();
            let Some(running) = &mut self.passkeys.running else {
                return;
            };
            let step = running.asking.step(running.step);
            let Some((number, step)) = step.filter(|_| !running.is_cancelled) else {
                return;
            };
            running.step = number;
            let is_new = running.window.is_none();
            let window = (running.window)
                .get_or_insert_with(|| PasskeyWindow::new(self.context.clone()));
            window.show(step, &mut self.fonts, room);
            if is_new {
                // The keys go to it right away.
                self.focus_address(false);
            }
            // What was chosen with the Tab key belongs to the question before.
            self.focus = None;
            self.update_ime();
            self.window.request_redraw();
        }
    }

    /// Those on this computer, for the settings.
    pub fn kept() -> Vec<Passkey> {
        let store = file().and_then(|file| Store::open(&file));
        store.map_or(Vec::new(), |store| store.all())
    }

    pub fn remove(id: &str) -> Result<(), String> {
        let store = file().and_then(|file| Store::open(&file));
        let id = sanderling_passkeys::from_base64url(id);
        let removed = store.zip(id).and_then(|(store, id)| store.remove(&id).ok());
        removed.ok_or_else(|| "The passkey could not be removed.".into())
    }
}

#[cfg(not(windows))]
pub(super) use own::{kept, remove, start};

/// The number that Windows has for it.
#[cfg(windows)]
fn handle(window: &crate::window::Window) -> Option<isize> {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    match window.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get()),
        _ => None,
    }
}
