//! The window, which counts the system's text size into its scale.
//!
//! Chromium does the same, so that pages are as large in Sanderling as there.

use std::cell::Cell;
use std::ops::Deref;

use winit::dpi::LogicalSize;
#[cfg(windows)]
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::Window as SystemWindow;

use crate::frame::Frame;

/// With room for the buttons, the address and the frame's own buttons in one row.
const SMALLEST: LogicalSize<f64> = LogicalSize::new(500.0, 200.0);
const USUAL: LogicalSize<f64> = LogicalSize::new(1280.0, 800.0);

/// Whether a window of the usual size would stick out, or leaves no room for a taskbar. That is so on
/// many laptops: at 150 %, 1920 x 1080 leaves 1280 x 720, and 1920 x 1200 leaves 1280 x 800.
pub fn is_small(screen: LogicalSize<f64>) -> bool {
    screen.width <= USUAL.width || screen.height <= USUAL.height
}

/// How large a window opens. The size that it had the last time can be from a larger screen.
pub fn first_size(last: Option<(f64, f64)>, screen: Option<LogicalSize<f64>>) -> LogicalSize<f64> {
    let Some((width, height)) = last else {
        // It opens maximized on a small screen. This is what it goes back to from there.
        return (screen.filter(|screen| is_small(*screen))).map_or(USUAL, |screen| {
            LogicalSize::new(screen.width * 0.8, screen.height * 0.8)
        });
    };
    let most = screen.unwrap_or(LogicalSize::new(f64::MAX, f64::MAX));
    LogicalSize::new(
        width.min(most.width).max(SMALLEST.width),
        height.min(most.height).max(SMALLEST.height),
    )
}

pub struct Window {
    window: SystemWindow,
    pub frame: Frame,
    /// As the last event said. With X11, winit's window keeps the scale that it opened with when
    /// the user changes it.
    screen_scale: Cell<f64>,
    text_size: Cell<f64>,
    interface_size: Cell<f64>,
    chosen_size: Cell<Option<(f64, f64)>>,
    was_maximized: Cell<bool>,
    /// Whether the taskbar has been told what starts the browser again.
    #[cfg(windows)]
    has_restart: bool,
}

impl Window {
    pub fn new(window: SystemWindow, frame: Frame, text_size: f64) -> Self {
        let window = Self {
            screen_scale: Cell::new(window.scale_factor()),
            text_size: Cell::new(0.0),
            interface_size: Cell::new(1.0),
            chosen_size: Cell::new(None),
            was_maximized: Cell::new(false),
            #[cfg(windows)]
            has_restart: number(&window).is_some_and(crate::updates::set_restart),
            window,
            frame,
        };
        window.set_text_size(text_size);
        window.note_size();
        window
    }

    /// Returns whether this changes the scale.
    pub fn set_text_size(&self, size: f64) -> bool {
        if self.text_size.replace(size) == size {
            return false;
        }
        self.set_smallest();
        true
    }

    /// How large the browser's own interface is, where 1 is as large as pages. Returns whether this
    /// changes the scale.
    pub fn set_interface_size(&self, size: f64) -> bool {
        if self.interface_size.replace(size) == size {
            return false;
        }
        self.set_smallest();
        true
    }

    fn set_smallest(&self) {
        let size = self.text_size.get() * self.interface_size.get();
        let smallest = LogicalSize::new(SMALLEST.width * size, SMALLEST.height * size);
        self.frame.set_smallest(&self.window, smallest);
    }

    /// Call this when the size has changed, for `chosen_size` and `was_maximized`.
    pub fn note_size(&self) {
        // Neither of them is a size to open with. Windows also forgets that a window was maximized
        // while it is minimized.
        if self.window.is_minimized() == Some(true) || self.window.fullscreen().is_some() {
            return;
        }
        let is_maximized = self.window.is_maximized();
        self.was_maximized.set(is_maximized);
        let size = self.window.inner_size();
        if !is_maximized && size.width > 0 && size.height > 0 {
            let size: LogicalSize<f64> = size.to_logical(self.screen_scale.get());
            self.chosen_size.set(Some((size.width, size.height)));
        }
    }

    /// The width and the height that the user has given it, without the scale of the screen. None if
    /// it was never anything but maximized.
    pub fn chosen_size(&self) -> Option<(f64, f64)> {
        self.chosen_size.get()
    }

    /// Whether it is maximized, or was before it was minimized or filled the screen.
    pub fn was_maximized(&self) -> bool {
        self.was_maximized.get()
    }

    pub fn set_screen_scale(&self, scale: f64) {
        self.screen_scale.set(scale);
    }

    /// Pixels of the screen for each pixel that pages count in.
    pub fn page_scale(&self) -> f64 {
        self.screen_scale.get() * self.text_size.get()
    }

    /// Pixels of the screen for each pixel that the browser's own interface counts in. It hides the method of the system's window, which does not know about the text size.
    pub fn scale_factor(&self) -> f64 {
        self.page_scale() * self.interface_size.get()
    }
}

#[cfg(windows)]
impl Drop for Window {
    fn drop(&mut self) {
        if self.has_restart
            && let Some(number) = number(&self.window)
        {
            let _ = sanderling_updater::windows::forget_restart(number);
        }
    }
}

/// The number that Windows has for it.
#[cfg(windows)]
fn number(window: &SystemWindow) -> Option<isize> {
    match window.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get()),
        _ => None,
    }
}

impl Deref for Window {
    type Target = SystemWindow;

    fn deref(&self) -> &SystemWindow {
        &self.window
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_as_large_as_the_last_time() {
        let screen = Some(LogicalSize::new(1024.0, 768.0));
        assert_eq!(
            first_size(Some((900.0, 700.0)), screen),
            LogicalSize::new(900.0, 700.0)
        );
        // From a larger screen.
        assert_eq!(
            first_size(Some((1900.0, 1000.0)), screen),
            LogicalSize::new(1024.0, 768.0)
        );
        assert_eq!(
            first_size(Some((1900.0, 1000.0)), None),
            LogicalSize::new(1900.0, 1000.0)
        );
        // Changed by hand.
        assert_eq!(first_size(Some((-1.0, 0.0)), None), SMALLEST);
    }

    #[test]
    fn fits_on_the_screen_the_first_time() {
        let full_hd = LogicalSize::new(1920.0, 1080.0);
        assert!(!is_small(full_hd));
        assert_eq!(first_size(None, Some(full_hd)), USUAL);
        // It would fit, but not above a taskbar.
        assert!(is_small(USUAL));
        assert_eq!(first_size(None, None), USUAL);
        // The same screen at 150 %.
        let laptop = LogicalSize::new(1280.0, 720.0);
        assert!(is_small(laptop));
        assert_eq!(
            first_size(None, Some(laptop)),
            LogicalSize::new(1024.0, 576.0)
        );
        assert!(is_small(LogicalSize::new(1024.0, 1366.0)));
    }
}
