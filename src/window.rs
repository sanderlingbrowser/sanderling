//! The window, which counts the system's text size into its scale.
//!
//! Chromium does the same, so that pages are as large in Sanderling as there.

use std::cell::Cell;
use std::ops::Deref;

use winit::dpi::LogicalSize;
use winit::window::Window as SystemWindow;

const SMALLEST: LogicalSize<f64> = LogicalSize::new(360.0, 200.0);

pub struct Window {
    window: SystemWindow,
    /// As the last event said. With X11, winit's window keeps the scale that it opened with when
    /// the user changes it.
    screen_scale: Cell<f64>,
    text_size: Cell<f64>,
}

impl Window {
    pub fn new(window: SystemWindow, text_size: f64) -> Self {
        let window = Self {
            screen_scale: Cell::new(window.scale_factor()),
            text_size: Cell::new(0.0),
            window,
        };
        window.set_text_size(text_size);
        window
    }

    /// Returns whether this changes the scale.
    pub fn set_text_size(&self, size: f64) -> bool {
        if self.text_size.replace(size) == size {
            return false;
        }
        let smallest = LogicalSize::new(SMALLEST.width * size, SMALLEST.height * size);
        self.window.set_min_inner_size(Some(smallest));
        true
    }

    pub fn set_screen_scale(&self, scale: f64) {
        self.screen_scale.set(scale);
    }

    /// Pixels of the screen for each pixel that pages and the browser's own interface count in.
    /// It hides the method of the system's window, which does not know about the text size.
    pub fn scale_factor(&self) -> f64 {
        self.screen_scale.get() * self.text_size.get()
    }
}

impl Deref for Window {
    type Target = SystemWindow;

    fn deref(&self) -> &SystemWindow {
        &self.window
    }
}
