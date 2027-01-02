//! The panel of an extension beside the page, `chrome.sidePanel`: its page, and the bar over that
//! with the extension's name. Which one shows is decided in `extensions/side_panel.rs`.

use std::cell::Cell;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use euclid::{Point2D, Rect as Area, Scale, Size2D};
use sanderling::extensions::{self, Extensions, PanelId, SCHEME};
use sanderling::spelling;
use servo::accesskit::TreeUpdate;
use servo::spelling::SpellingAnswer;
use servo::{
    GenericCallback,
    ConsoleLogLevel, CreateNewWebViewRequest, Cursor, DevicePoint, EmbedderControl,
    EmbedderControlId, InputEvent, LoadStatus, MouseLeftViewportEvent, NavigationRequest, OutsideLink,
    OffscreenRenderingContext, RenderingContext, ScreenGeometry, Servo, StringRequest, Theme,
    UserContentManager, WebView, WebViewBuilder, WebViewDelegate, WebViewId,
    WindowRenderingContext, WorldDocumentId, WorldMessage,
};
use url::Url;
use vello_cpu::Pixmap;
use vello_cpu::kurbo::{Point, Rect};
use winit::dpi::PhysicalSize;

use crate::browser::accessible;
use crate::canvas::Canvas;
use crate::on_screen;
use crate::strip::{CROSS, colors, draw_icon, draw_lines, mix, rounded, scaled};
use crate::tabs::{AppLink, Tabs};
use crate::text::Fonts;
use crate::window::Window;

// Sizes are in pixels of a screen without scaling.

/// The same as in Chrome.
pub const WIDTH: f64 = 360.0;
pub const NARROWEST: f64 = 280.0;
pub const WIDEST: f64 = 900.0;
const HEADER: f64 = 40.0;
/// The part of the left edge that can be dragged.
const EDGE: f64 = 5.0;
const CLOSE: f64 = 24.0;

/// What a click on the panel is for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Part {
    Edge,
    Close,
    /// The rest of the bar with the name.
    Header,
    Page,
}

/// Where the panel is on the window, in pixels of the screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    pub scale: f64,
}

impl Place {
    fn line(&self) -> i32 {
        (self.scale.round() as i32).max(1)
    }

    fn header(&self) -> i32 {
        ((HEADER * self.scale).round() as i32).min(self.height)
    }

    fn page_size(&self) -> PhysicalSize<u32> {
        let side = |length: i32| length.max(1) as u32;
        PhysicalSize::new(
            side(self.width - self.line()),
            side(self.height - self.header()),
        )
    }

    /// The place of the page's top left on the window.
    pub fn page_corner(&self) -> (i32, i32) {
        (self.left + self.line(), self.top + self.header())
    }

    /// In pixels without scaling, from the top left of the panel.
    fn close(&self) -> Rect {
        let right = f64::from(self.width) / self.scale - 8.0;
        let middle = HEADER / 2.0;
        Rect::new(
            right - CLOSE,
            middle - CLOSE / 2.0,
            right,
            middle + CLOSE / 2.0,
        )
    }

    pub fn at(&self, point: DevicePoint) -> Option<Part> {
        let x = f64::from(point.x) - f64::from(self.left);
        let y = f64::from(point.y) - f64::from(self.top);
        if !(0.0..f64::from(self.width)).contains(&x) || !(0.0..f64::from(self.height)).contains(&y)
        {
            return None;
        }
        Some(if x < EDGE * self.scale {
            Part::Edge
        } else if y >= f64::from(self.header()) {
            Part::Page
        } else if self.close().contains((x / self.scale, y / self.scale)) {
            Part::Close
        } else {
            Part::Header
        })
    }
}

/// The same as another only if it is the same picture in memory, which is quick to see.
struct Icon(Arc<Pixmap>);

impl PartialEq for Icon {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// What the bar shows, to draw it only when that has changed.
#[derive(PartialEq)]
struct Header {
    name: String,
    icon: Option<Icon>,
    is_close_hovered: bool,
    theme: winit::window::Theme,
    place: Place,
}

pub struct SidePanel {
    window_context: Rc<WindowRenderingContext>,
    canvas: Canvas,
    drawn: Option<Header>,
    /// Those of panels that are open, also where another tab is in front.
    pages: Vec<Page>,
    /// The one that shows.
    shown: Option<PanelId>,
    name: String,
    /// Whether it gets the keys.
    is_focused: bool,
    pub is_resizing: bool,
    pub is_close_hovered: bool,
}

/// What it takes to open a page.
pub struct Surroundings<'a> {
    pub servo: &'a Servo,
    pub window: Rc<Window>,
    pub content: Rc<UserContentManager>,
    pub extensions: Rc<Extensions>,
    pub tabs: &'a Rc<Tabs>,
    pub theme: Theme,
}

struct Page {
    id: PanelId,
    /// What the extension has asked for. Its scripts can have gone on from there.
    url: Url,
    webview: WebView,
    context: Rc<OffscreenRenderingContext>,
    state: Rc<State>,
}

struct State {
    window: Rc<Window>,
    extensions: Rc<Extensions>,
    /// They hold on to the engine, which holds on to this.
    tabs: Weak<Tabs>,
    /// Nothing shows before the page has something to show.
    is_ready: Cell<bool>,
    has_picture: Cell<bool>,
    is_closed: Cell<bool>,
    has_mouse: Cell<bool>,
}

impl WebViewDelegate for State {
    fn check_spelling(
        &self,
        _: WebView,
        words: Vec<String>,
        answer: GenericCallback<SpellingAnswer>,
    ) {
        spelling::check(words, answer);
    }

    fn notify_accessibility_tree_update(&self, webview: WebView, update: TreeUpdate) {
        accessible::pages::note(&webview, update);
    }

    fn screen_geometry(&self, _: WebView) -> Option<ScreenGeometry> {
        on_screen::geometry(&self.window)
    }

    fn notify_new_frame_ready(&self, _: WebView) {
        if self.is_ready.get() {
            self.has_picture.set(true);
        }
        self.window.request_redraw();
    }

    fn notify_load_status_changed(&self, _: WebView, status: LoadStatus) {
        if status != LoadStatus::Started {
            self.is_ready.set(true);
        }
    }

    fn notify_cursor_changed(&self, _: WebView, cursor: Cursor) {
        if self.has_mouse.get()
            && let Some(tabs) = self.tabs.upgrade()
        {
            tabs.show_cursor(cursor);
        }
    }

    /// The panel has no address bar, so it shows only the extension's own pages. Others go to a tab.
    fn request_navigation(&self, webview: WebView, request: NavigationRequest) {
        let is_own = |url: &Url| {
            url.scheme() == SCHEME && webview.url().is_none_or(|own| own.host() == url.host())
        };
        let url = &request.url;
        if !request.is_top_level || is_own(url) || matches!(url.scheme(), "about" | "javascript") {
            return request.allow();
        }
        if matches!(url.scheme(), "http" | "https")
            && let Some(tabs) = self.tabs.upgrade()
        {
            tabs.open_new(Some(url.clone()), true);
        }
        request.deny();
    }

    fn request_outside_link(&self, _: WebView, link: OutsideLink) {
        // The question comes over the tab beside it.
        if let Some(tabs) = self.tabs.upgrade()
            && !link.is_in_frame
        {
            tabs.app_links.borrow_mut().push(AppLink {
                page: tabs.page().map(|page| page.id()),
                url: link.url.into_url(),
                from: Url::parse(&link.from.ascii_serialization()).ok(),
                is_from_user: false,
            });
        }
        self.window.request_redraw();
    }

    fn request_create_new(&self, _: WebView, request: CreateNewWebViewRequest) {
        if let Some(tabs) = self.tabs.upgrade() {
            tabs.open_from_panel(request);
        }
    }

    fn show_embedder_control(&self, webview: WebView, control: EmbedderControl) {
        if let Some(tabs) = self.tabs.upgrade() {
            tabs.controls.borrow_mut().push((webview.id(), control));
        }
        self.window.request_redraw();
    }

    fn hide_embedder_control(&self, _: WebView, id: EmbedderControlId) {
        if let Some(tabs) = self.tabs.upgrade() {
            tabs.hidden_controls.borrow_mut().push(id);
        }
        self.window.request_redraw();
    }

    fn show_console_message(&self, _: WebView, level: ConsoleLogLevel, message: String) {
        if matches!(level, ConsoleLogLevel::Error | ConsoleLogLevel::Warn) {
            eprintln!("sanderling: from an extension's side panel: {message}");
        }
    }

    /// The page has called `window.close()`.
    fn notify_closed(&self, _: WebView) {
        self.is_closed.set(true);
        self.window.request_redraw();
    }

    fn notify_crashed(&self, _: WebView, reason: String, _: Option<String>) {
        eprintln!("sanderling: an extension's side panel crashed: {reason}");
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
    fn open(
        panel: &extensions::SidePanel,
        with: &Surroundings,
        window_context: &Rc<WindowRenderingContext>,
        size: PhysicalSize<u32>,
    ) -> Self {
        let context = Rc::new(window_context.offscreen_context(size));
        let state = Rc::new(State {
            window: with.window.clone(),
            extensions: with.extensions.clone(),
            tabs: Rc::downgrade(with.tabs),
            is_ready: Cell::default(),
            has_picture: Cell::default(),
            is_closed: Cell::default(),
            has_mouse: Cell::default(),
        });
        let webview = WebViewBuilder::new(with.servo, context.clone())
            .user_content_manager(with.content.clone())
            .hidpi_scale_factor(Scale::new(with.window.page_scale() as f32))
            .delegate(state.clone())
            .url(panel.url.clone())
            .build();
        webview.notify_theme_change(with.theme);
        webview.set_focused(false);
        Self {
            id: panel.id.clone(),
            url: panel.url.clone(),
            webview,
            context,
            state,
        }
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        self.webview.hide();
        self.state.extensions.page_closed(self.webview.id());
    }
}

impl SidePanel {
    pub fn new(window_context: Rc<WindowRenderingContext>) -> Self {
        Self {
            canvas: Canvas::new(window_context.clone()),
            window_context,
            drawn: None,
            pages: Vec::new(),
            shown: None,
            name: String::new(),
            is_focused: false,
            is_resizing: false,
            is_close_hovered: false,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.pages.is_empty()
    }

    pub fn shown(&self) -> Option<&PanelId> {
        self.shown.as_ref()
    }

    /// What the user calls it.
    pub fn name(&self) -> &str {
        &self.name
    }

    fn page(&self) -> Option<&Page> {
        let shown = self.shown.as_ref()?;
        self.pages.iter().find(|page| page.id == *shown)
    }

    pub fn page_id(&self) -> Option<WebViewId> {
        Some(self.page()?.webview.id())
    }

    pub fn webview(&self) -> Option<WebView> {
        Some(self.page()?.webview.clone())
    }

    pub fn is_focused(&self) -> bool {
        self.is_focused && self.shown.is_some()
    }

    pub fn set_focused(&mut self, is_focused: bool) {
        self.is_focused = is_focused && self.shown.is_some();
        if let Some(page) = self.page() {
            page.webview.set_focused(self.is_focused);
        }
    }

    /// Those whose pages have closed themselves.
    pub fn closed(&self) -> Vec<PanelId> {
        let closed = self.pages.iter().filter(|page| page.state.is_closed.get());
        closed.map(|page| page.id.clone()).collect()
    }

    pub fn keep(&mut self, is_open: impl Fn(&PanelId) -> bool) {
        self.pages.retain(|page| is_open(&page.id));
    }

    /// Shows a panel in place of the one before. None shows none.
    pub fn show(
        &mut self,
        wanted: Option<extensions::SidePanel>,
        with: &Surroundings,
        place: Place,
    ) {
        let id = wanted.as_ref().map(|panel| panel.id.clone());
        if self.shown != id {
            self.mouse_left();
            self.set_focused(false);
            if let Some(before) = self.page() {
                before.webview.hide();
            }
            self.is_resizing = false;
            self.is_close_hovered = false;
        }
        if let Some(wanted) = wanted {
            match self.pages.iter_mut().find(|page| page.id == wanted.id) {
                Some(page) => {
                    if page.url != wanted.url {
                        page.webview.load(wanted.url.clone());
                        page.url = wanted.url;
                    }
                    if self.shown != id {
                        page.webview.show();
                    }
                }
                None => {
                    let size = place.page_size();
                    let page = Page::open(&wanted, with, &self.window_context, size);
                    self.pages.push(page);
                }
            }
            self.name = wanted.name;
        }
        self.shown = id;
    }

    pub fn close_all(&mut self) {
        self.shown = None;
        self.pages.clear();
    }

    pub fn set_theme(&self, theme: Theme) {
        for page in &self.pages {
            page.webview.notify_theme_change(theme);
        }
    }

    pub fn set_scale(&self, scale: f64) {
        for page in &self.pages {
            page.webview
                .set_hidpi_scale_factor(Scale::new(scale as f32));
        }
    }

    /// Draws the page, but not on the window yet. Call this before drawing the window's page.
    pub fn prepare(&self, place: Place) {
        let Some(page) = self.page() else { return };
        let size = place.page_size();
        if size != page.context.size() {
            page.webview.resize(size);
        }
        page.webview.paint();
    }

    pub fn draw(
        &mut self,
        fonts: &mut Fonts,
        theme: winit::window::Theme,
        icon: Option<Arc<Pixmap>>,
        place: Place,
    ) {
        let colors = colors(theme);
        let (line, header) = (place.line(), place.header());
        let inside = (
            place.left + line,
            place.top,
            place.width - line,
            place.height,
        );
        // Until the page is there.
        self.canvas.fill_window(inside, colors.front);
        self.draw_header(fonts, theme, icon, place);
        self.canvas.show(place.left, place.top);
        let edge = (place.left, place.top, line, place.height);
        self.canvas
            .fill_window(edge, mix(colors.back, colors.faint, 0.3));
        let Some(page) = self.page().filter(|page| page.state.has_picture.get()) else {
            return;
        };
        if let Some(draw) = page.context.render_to_parent_callback() {
            let size = page.context.size();
            let window = self.window_context.size();
            let (left, top) = place.page_corner();
            debug_assert_eq!(top, place.top + header);
            // OpenGL counts from the bottom.
            let bottom = window.height as i32 - top - size.height as i32;
            let target = Area::new(
                Point2D::new(left, bottom),
                Size2D::new(size.width as i32, size.height as i32),
            );
            draw(&self.window_context.glow_gl_api(), target);
        }
    }

    fn draw_header(
        &mut self,
        fonts: &mut Fonts,
        theme: winit::window::Theme,
        icon: Option<Arc<Pixmap>>,
        place: Place,
    ) {
        let header = Header {
            name: self.name.clone(),
            icon: icon.map(Icon),
            is_close_hovered: self.is_close_hovered,
            theme,
            place,
        };
        if self.drawn.as_ref() == Some(&header) {
            return;
        }
        let colors = colors(theme);
        let scale = place.scale;
        let canvas = &mut self.canvas;
        canvas.begin(place.width.max(1) as u32, place.header().max(1) as u32);
        let width = f64::from(place.width) / scale;
        let whole = Rect::new(0.0, 0.0, width + 1.0, HEADER + 1.0);
        canvas.fill(&scaled(whole, scale), colors.front);
        let middle = HEADER / 2.0;
        draw_icon(
            canvas,
            Point::new(20.0, middle),
            header.icon.as_ref().map(|icon| &icon.0),
            false,
            scale,
            colors,
        );
        let close = place.close();
        let (left, right) = (36.0, close.x0 - 6.0);
        if right > left {
            let size = (13.0 * scale) as f32;
            let line = fonts.line(&header.name, size);
            canvas.clip(scaled(Rect::new(left, 0.0, right, HEADER), scale));
            let start = (left * scale, (middle + 4.7) * scale);
            canvas.text(&line, size, start, colors.text);
            canvas.unclip();
        }
        if header.is_close_hovered {
            canvas.fill(&rounded(close, 6.0, scale), colors.hover);
        }
        draw_lines(canvas, close.center(), CROSS, scale, colors.text);
        canvas.finish();
        self.drawn = Some(header);
    }

    pub fn notify_input_event(&self, event: InputEvent) {
        if let Some(page) = self.page() {
            page.webview.notify_input_event(event);
        }
    }

    /// The mouse is on the page. Returns the cursor for it if it has just come there.
    pub fn mouse_came(&self) -> Option<Cursor> {
        let page = self.page()?;
        (!page.state.has_mouse.replace(true)).then(|| page.webview.cursor())
    }

    pub fn mouse_left(&self) {
        if let Some(page) = self.page()
            && page.state.has_mouse.replace(false)
        {
            page.webview
                .notify_input_event(InputEvent::MouseLeftViewport(
                    MouseLeftViewportEvent::default(),
                ));
        }
    }

    pub fn has_mouse(&self) -> bool {
        self.page().is_some_and(|page| page.state.has_mouse.get())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts() {
        for scale in [1.0, 1.5, 2.0] {
            let of = |length: f64| (length * scale) as i32;
            let place = Place {
                left: of(640.0),
                top: of(80.0),
                width: of(360.0),
                height: of(700.0),
                scale,
            };
            let at =
                |x: f64, y: f64| place.at(DevicePoint::new((x * scale) as f32, (y * scale) as f32));
            assert_eq!(at(639.0, 100.0), None);
            assert_eq!(at(700.0, 79.0), None);
            assert_eq!(at(1000.0, 100.0), None);
            assert_eq!(at(642.0, 300.0), Some(Part::Edge));
            assert_eq!(at(700.0, 100.0), Some(Part::Header));
            assert_eq!(at(980.0, 100.0), Some(Part::Close));
            assert_eq!(at(700.0, 121.0), Some(Part::Page));
            let (left, top) = place.page_corner();
            let size = place.page_size();
            assert_eq!(left + size.width as i32, place.left + place.width);
            assert_eq!(top + size.height as i32, place.top + place.height);
        }
    }
}
