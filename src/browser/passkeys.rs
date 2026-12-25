//! Pages that make or use a passkey. Windows asks the person, in a window of its own on top of ours.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread;
use std::time::{Duration, Instant};

use sanderling_passkeys::{Answer, Asking, Refusal};
use servo::{EventLoopWaker, PasskeyRequest, WebViewId};

use super::{Browser, private};
use crate::tabs::PasskeyNews;
use crate::window::Window;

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
}

impl Running {
    fn cancel(&mut self) {
        if !self.is_cancelled {
            self.is_cancelled = true;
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
        let (Some(window), Some(asking)) = (handle(&self.window), Asking::new()) else {
            request.answer(Err(Refusal::NotSupported));
            return;
        };
        let asking = Arc::new(asking);
        let (sender, answer) = channel();
        let (question, origin) = (request.request().clone(), request.origin().to_owned());
        let (asker, waker) = (asking.clone(), self.waker.clone());
        let is_private = private::is_private();
        thread::spawn(move || {
            // The window may have closed in the meantime.
            let _ = sender.send(asker.ask(window, &question, &origin, is_private));
            waker.wake();
        });
        self.passkeys.running = Some(Running {
            page,
            request,
            asking,
            answer,
            is_cancelled: false,
        });
    }
}

/// The number that Windows has for it.
#[cfg(windows)]
fn handle(window: &Window) -> Option<isize> {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    match window.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get()),
        _ => None,
    }
}

#[cfg(not(windows))]
fn handle(_: &Window) -> Option<isize> {
    None
}
