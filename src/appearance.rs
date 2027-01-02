//! Whether the browser is light or dark: as the user has chosen, or else as the system is.
//!
//! winit knows the system's theme on Windows and macOS, and tells when it changes. On Linux it
//! knows nothing, so the desktop is asked here.

#[cfg(target_os = "linux")]
use std::cell::RefCell;
#[cfg(target_os = "linux")]
use std::sync::mpsc::{Receiver, channel};
#[cfg(target_os = "linux")]
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use serde::{Deserialize, Serialize};
use servo::EventLoopWaker;
use winit::window::{Theme, Window};

/// The same for what the browser itself draws.
pub fn reduces_motion() -> bool {
    servo::REDUCES_MOTION.load(std::sync::atomic::Ordering::Relaxed)
}

/// Tells the engine whether animations are switched off in the system's settings, which pages can
/// ask for. A change is seen after the next start.
pub fn read_reduced_motion() {
    // Asking takes longer than the start of the engine may wait, and is done before there is a page.
    #[cfg(target_os = "linux")]
    std::thread::spawn(|| {
        servo::REDUCES_MOTION.store(desktop::reduces_motion(), Ordering::Relaxed);
    });
    #[cfg(target_os = "macos")]
    {
        use std::sync::atomic::Ordering;

        // Safety: the method has no arguments, is there since macOS 10.12, and returns a BOOL.
        let reduces = unsafe {
            let workspace = objc2_app_kit::NSWorkspace::sharedWorkspace();
            objc2::msg_send![&*workspace, accessibilityDisplayShouldReduceMotion]
        };
        servo::REDUCES_MOTION.store(reduces, Ordering::Relaxed);
    }
    #[cfg(windows)]
    {
        use std::sync::atomic::Ordering;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW,
        };

        let mut is_animated: windows_sys::core::BOOL = 1;
        let place = (&raw mut is_animated).cast();
        // Safety: this setting is a BOOL, and there is room for one.
        let is_known = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, place, 0) };
        servo::REDUCES_MOTION.store(is_known != 0 && is_animated == 0, Ordering::Relaxed);
    }
}

/// What the user can choose instead of the system's theme.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    Light,
    Dark,
}

impl Appearance {
    pub fn theme(self) -> Theme {
        match self {
            Self::Light => Theme::Light,
            Self::Dark => Theme::Dark,
        }
    }
}

/// How long the first window waits for the desktop's answer, so that it does not open light and
/// then turn dark. The question is asked before the engine starts, which takes longer than most
/// answers.
#[cfg(target_os = "linux")]
const LONGEST_WAIT: std::time::Duration = std::time::Duration::from_millis(150);

/// Follows the system's theme while the browser runs.
pub struct SystemTheme {
    #[cfg(target_os = "linux")]
    is_dark: Arc<AtomicBool>,
    #[cfg(target_os = "linux")]
    waker: Box<dyn EventLoopWaker>,
    /// Says when the first answer is there.
    #[cfg(target_os = "linux")]
    first: RefCell<Option<Receiver<()>>>,
}

#[cfg(target_os = "linux")]
impl SystemTheme {
    /// `asks` is whether an answer is needed right away.
    pub fn new(waker: Box<dyn EventLoopWaker>, asks: bool) -> Self {
        let theme = Self {
            is_dark: Arc::default(),
            waker,
            first: RefCell::default(),
        };
        if !asks {
            return theme;
        }
        let (sender, first) = channel();
        theme.ask(move || {
            // Nobody may be waiting any more.
            let _ = sender.send(());
        });
        theme.first.replace(Some(first));
        theme
    }

    pub fn get(&self, _: &Window) -> Theme {
        if let Some(first) = self.first.take() {
            // Without an answer in time, the window changes once it comes.
            let _ = first.recv_timeout(LONGEST_WAIT);
        }
        match self.is_dark.load(Ordering::Relaxed) {
            true => Theme::Dark,
            false => Theme::Light,
        }
    }

    /// Looks again. The desktop's settings are another window, so the browser gets the focus after
    /// they were changed.
    pub fn refresh(&self) {
        self.ask(|| {});
    }

    fn ask(&self, then: impl FnOnce() + Send + 'static) {
        let (is_dark, waker) = (self.is_dark.clone(), self.waker.clone_box());
        std::thread::spawn(move || {
            let answer = desktop::is_dark();
            let is_new = is_dark.swap(answer, Ordering::Relaxed) != answer;
            then();
            if is_new {
                waker.wake();
            }
        });
    }
}

#[cfg(not(target_os = "linux"))]
impl SystemTheme {
    pub fn new(_: Box<dyn EventLoopWaker>, _: bool) -> Self {
        Self {}
    }

    /// On macOS, only while the window has no theme of its own.
    pub fn get(&self, window: &Window) -> Theme {
        window.theme().unwrap_or(Theme::Light)
    }

    pub fn refresh(&self) {}
}

#[cfg(target_os = "linux")]
mod desktop {
    use std::process::{Command, Stdio};

    /// Asks the desktop portal first, which GNOME, KDE and others answer, and then GNOME's
    /// settings, which others such as Cinnamon use as well.
    pub fn is_dark() -> bool {
        let portal = [
            "call",
            "--session",
            "--timeout=2",
            "--dest=org.freedesktop.portal.Desktop",
            "--object-path=/org/freedesktop/portal/desktop",
            "--method=org.freedesktop.portal.Settings.Read",
            "org.freedesktop.appearance",
            "color-scheme",
        ];
        if let Some(is_dark) = run("gdbus", &portal).and_then(|answer| from_portal(&answer)) {
            return is_dark;
        }
        let setting = |name| run("gsettings", &["get", "org.gnome.desktop.interface", name]);
        setting("color-scheme").is_some_and(|scheme| scheme.contains("prefer-dark"))
            || setting("gtk-theme").is_some_and(|name| is_dark_name(&name))
    }

    /// GNOME's switch for animations, which the settings of most desktops for GTK carry as well.
    pub fn reduces_motion() -> bool {
        let arguments = ["get", "org.gnome.desktop.interface", "enable-animations"];
        run("gsettings", &arguments).is_some_and(|answer| answer.trim() == "false")
    }

    fn run(program: &str, arguments: &[&str]) -> Option<String> {
        let mut command = Command::new(program);
        command.args(arguments).stderr(Stdio::null());
        let answer = command.stdin(Stdio::null()).output().ok()?;
        let text = answer.status.success().then_some(answer.stdout)?;
        String::from_utf8(text).ok()
    }

    /// Reads `(<<uint32 1>>,)`. 1 is dark, 2 is light, and 0 is no preference, as with older
    /// themes that only say it in their name.
    pub fn from_portal(answer: &str) -> Option<bool> {
        let (_, number) = answer.split_once("uint32 ")?;
        match number.split('>').next()? {
            "1" => Some(true),
            "2" => Some(false),
            _ => None,
        }
    }

    /// Such as `'Yaru-dark'` or `'Mint-Y-Dark-Aqua'`.
    pub fn is_dark_name(theme: &str) -> bool {
        let name = theme.trim().trim_matches('\'').to_lowercase();
        name.split(['-', '_', ':', ' ']).any(|part| part == "dark")
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::desktop::{from_portal, is_dark_name};

    #[test]
    fn reading_what_the_desktop_says() {
        assert_eq!(from_portal("(<<uint32 1>>,)\n"), Some(true));
        assert_eq!(from_portal("(<<uint32 2>>,)\n"), Some(false));
        assert_eq!(from_portal("(<<uint32 0>>,)\n"), None);
        assert_eq!(from_portal(""), None);
        assert!(is_dark_name("'Yaru-dark'\n"));
        assert!(is_dark_name("'Mint-Y-Dark-Aqua'\n"));
        assert!(!is_dark_name("'Adwaita'\n"));
        assert!(!is_dark_name("'Darkula-light'\n"));
    }
}
