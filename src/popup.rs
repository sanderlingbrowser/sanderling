//! The page of an extension's button, drawn over a corner of the browser's window.

use std::cell::Cell;
use std::rc::Rc;

use crate::on_screen;
use crate::window::Window;
use euclid::{Point2D, Rect, Scale, Size2D};
use sanderling::extensions::Extensions;
use servo::{
    ConsoleLogLevel, DevicePoint, InputEvent, JSValue, LoadStatus, OffscreenRenderingContext,
    RenderingContext, ScreenGeometry, Servo, StringRequest, UserContentManager, WebView,
    WebViewBuilder, WebViewDelegate, WindowRenderingContext, WorldDocumentId, WorldMessage,
};
use url::Url;
use winit::dpi::PhysicalSize;

/// The same limits as in Chrome, in the page's pixels.
const SMALLEST: f64 = 25.0;
const LARGEST: (f64, f64) = (800.0, 600.0);
/// The distance to the window's edges.
const MARGIN: u32 = 8;

/// Makes the page as wide as its content once, with a thin line around it, and says how large it
/// is.
const MEASURE: &str = "(() => {
    const page = document.documentElement;
    if (!page.style.width) {
        page.style.width = 'max-content';
        page.style.outline = '1px solid #8888';
        page.style.outlineOffset = '-1px';
    }
    const { width, height } = page.getBoundingClientRect();
    return [width, height];
})()";

pub struct Popup {
    webview: WebView,
    context: Rc<OffscreenRenderingContext>,
    window_context: Rc<WindowRenderingContext>,
    page: Rc<Page>,
    /// The place on the window for the page's top right.
    right: i32,
    top: i32,
}

struct Page {
    window: Rc<Window>,
    extensions: Rc<Extensions>,
    /// Nothing shows before the page has loaded, so that it does not change size on screen.
    is_loaded: Cell<bool>,
    is_closed: Cell<bool>,
    /// In the page's pixels.
    content_size: Rc<Cell<Option<(f64, f64)>>>,
}

impl WebViewDelegate for Page {
    fn screen_geometry(&self, _: WebView) -> Option<ScreenGeometry> {
        on_screen::geometry(&self.window)
    }

    fn notify_new_frame_ready(&self, webview: WebView) {
        if self.is_loaded.get() {
            self.measure(&webview);
        }
        self.window.request_redraw();
    }

    fn notify_load_status_changed(&self, webview: WebView, status: LoadStatus) {
        if status == LoadStatus::Complete {
            self.is_loaded.set(true);
            self.measure(&webview);
        }
    }

    fn show_console_message(&self, _: WebView, level: ConsoleLogLevel, message: String) {
        if matches!(level, ConsoleLogLevel::Error | ConsoleLogLevel::Warn) {
            eprintln!("sanderling: from an extension's popup: {message}");
        }
    }

    /// The page has called `window.close()`.
    fn notify_closed(&self, _: WebView) {
        self.is_closed.set(true);
        self.window.request_redraw();
    }

    fn handle_world_message(
        &self,
        webview: WebView,
        message: WorldMessage,
        request: StringRequest,
    ) {
        self.extensions.handle(&webview, message, request);
    }

    fn handle_world_document_closed(&self, _: WebView, document: WorldDocumentId) {
        self.extensions.document_closed(document);
    }
}

impl Page {
    fn measure(&self, webview: &WebView) {
        let window = self.window.clone();
        let content_size = self.content_size.clone();
        webview.evaluate_javascript(MEASURE, move |result| {
            if let Ok(JSValue::Array(size)) = result
                && let [JSValue::Number(width), JSValue::Number(height)] = size[..]
                && content_size.replace(Some((width, height))) != Some((width, height))
            {
                window.request_redraw();
            }
        });
    }
}

impl Popup {
    pub fn open(
        servo: &Servo,
        window: Rc<Window>,
        window_context: Rc<WindowRenderingContext>,
        content: Rc<UserContentManager>,
        extensions: Rc<Extensions>,
        url: Url,
        (right, top): (i32, i32),
    ) -> Self {
        let scale = window.scale_factor();
        let size = physical(LARGEST, scale, room(&window, top));
        let context = Rc::new(window_context.offscreen_context(size));
        let page = Rc::new(Page {
            window,
            extensions,
            is_loaded: Cell::new(false),
            is_closed: Cell::new(false),
            content_size: Rc::default(),
        });
        let webview = WebViewBuilder::new(servo, context.clone())
            .user_content_manager(content)
            .hidpi_scale_factor(Scale::new(scale as f32))
            .delegate(page.clone())
            .url(url)
            .build();
        Self {
            webview,
            context,
            window_context,
            page,
            right,
            top,
        }
    }

    pub fn is_closed(&self) -> bool {
        self.page.is_closed.get()
    }

    fn is_visible(&self) -> bool {
        self.page.is_loaded.get() && self.page.content_size.get().is_some()
    }

    /// Draws the page, but not on the window yet. Call this before drawing the window's page.
    pub fn prepare(&self) {
        if let Some(size) = self.page.content_size.get() {
            let window = &self.page.window;
            let size = physical(size, window.scale_factor(), room(window, self.top));
            if size != self.context.size() {
                self.webview.resize(size);
            }
        }
        self.webview.paint();
    }

    /// Puts the page over what is on the window.
    pub fn draw(&self) {
        if !self.is_visible() {
            return;
        }
        if let Some(draw) = self.context.render_to_parent_callback() {
            let size = self.context.size();
            let window = self.window_context.size();
            let corner = self.corner();
            // OpenGL counts from the bottom.
            let bottom = window.height as i32 - corner.y - size.height as i32;
            let target = Rect::new(
                Point2D::new(corner.x, bottom),
                Size2D::new(size.width as i32, size.height as i32),
            );
            draw(&self.window_context.glow_gl_api(), target);
        }
    }

    /// The place of the page's top left on the window.
    fn corner(&self) -> Point2D<i32, euclid::UnknownUnit> {
        Point2D::new(
            (self.right - self.context.size().width as i32).max(0),
            self.top,
        )
    }

    /// The point on the popup's page for one on the window, if the popup is there.
    pub fn point(&self, on_window: DevicePoint) -> Option<DevicePoint> {
        let size = self.context.size();
        let corner = self.corner();
        let point = DevicePoint::new(on_window.x - corner.x as f32, on_window.y - corner.y as f32);
        let is_inside = (0.0..size.width as f32).contains(&point.x)
            && (0.0..size.height as f32).contains(&point.y);
        (is_inside && self.is_visible()).then_some(point)
    }

    pub fn notify_input_event(&self, event: InputEvent) {
        self.webview.notify_input_event(event);
    }
}

impl Drop for Popup {
    fn drop(&mut self) {
        self.page.extensions.page_closed(self.webview.id());
    }
}

/// The part of the window below a height.
fn room(window: &Window, top: i32) -> PhysicalSize<u32> {
    let size = window.inner_size();
    PhysicalSize::new(size.width, size.height.saturating_sub(top as u32))
}

/// The size on the screen for one in the page's pixels, within what fits on the window.
fn physical(
    (width, height): (f64, f64),
    scale: f64,
    window: PhysicalSize<u32>,
) -> PhysicalSize<u32> {
    let side = |length: f64, largest: f64, window: u32| {
        let length = length.clamp(SMALLEST, largest) * scale;
        (length.ceil() as u32).clamp(1, window.saturating_sub(2 * MARGIN).max(1))
    };
    PhysicalSize::new(
        side(width, LARGEST.0, window.width),
        side(height, LARGEST.1, window.height),
    )
}
