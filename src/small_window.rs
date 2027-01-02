//! A film in a small window that stays above all others, also those of other programs. The page
//! sends the pictures in the size that they have here (`servo::small_window`), and hears what the
//! user does with the window. There is one at a time, as in other browsers.

use std::error::Error;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use servo::small_window::{SmallPicture, SmallWindowEvent, SmallWindowMessage};
use servo::{GenericCallback, RenderingContext, WebViewId, WindowRenderingContext};
use vello_cpu::Pixmap;
use vello_cpu::kurbo::{BezPath, Circle, Point, Rect, Size};
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, KeyEvent, MouseButton, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::{Key, NamedKey};
use winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use winit::window::{CursorIcon, ResizeDirection, Window, WindowId, WindowLevel};

use crate::canvas::{Canvas, Color};

/// The sides of a new window are at most this much of the screen's.
const PART_OF_SCREEN: f64 = 0.28;
/// As large as the buttons need it.
const SMALLEST: LogicalSize<f64> = LogicalSize::new(200.0, 112.0);
/// How far it is from the corner of the screen.
const MARGIN: f64 = 24.0;
/// How wide the edge is that changes the size.
const EDGE: f64 = 6.0;
const BUTTON: f64 = 16.0;
const LARGE_BUTTON: f64 = 24.0;
/// How long the buttons stay once the mouse rests.
const SHOWN_FOR: Duration = Duration::from_millis(2500);
/// When the size has not changed for so long, the window takes the shape of the film.
const SETTLED_AFTER: Duration = Duration::from_millis(250);

/// Where the last one was, for the next.
#[derive(Clone, Copy)]
pub struct Place {
    /// None where the system does not say.
    position: Option<PhysicalPosition<i32>>,
    size: PhysicalSize<u32>,
}

/// What a page has asked for.
pub struct Opening {
    pub page: WebViewId,
    pub id: u64,
    pub film: (u32, u32),
    pub is_paused: bool,
    pub events: GenericCallback<SmallWindowEvent>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Button {
    Back,
    Close,
    Play,
}

/// What the browser has to do after an event.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Outcome {
    Nothing,
    Close,
    /// The user wants to see the tab, and the window goes.
    BackToTab,
}

pub struct SmallWindow {
    page: WebViewId,
    id: u64,
    events: GenericCallback<SmallWindowEvent>,
    film: (u32, u32),
    is_paused: bool,
    picture: Option<SmallPicture>,
    /// How many pictures the page does not know to be shown.
    unseen: u32,
    mouse: Option<Point>,
    mouse_moved_at: Instant,
    pressed: Option<Button>,
    are_buttons_shown: bool,
    resized_at: Option<Instant>,
    /// The size that the page was told last.
    told: Option<PhysicalSize<u32>>,
    // In this order: what is drawn on goes last.
    canvas: Canvas,
    context: Rc<WindowRenderingContext>,
    window: Window,
}

impl SmallWindow {
    pub fn open(
        event_loop: &ActiveEventLoop,
        opening: Opening,
        title: &str,
        browser: &crate::window::Window,
        last: Option<Place>,
    ) -> Result<Self, Box<dyn Error>> {
        let monitor = browser.current_monitor().or_else(|| browser.primary_monitor());
        let scale = browser.page_scale();
        let size = match (last, &monitor) {
            (Some(last), _) => {
                // As much room as the last one had, in the shape of this film.
                let area = f64::from(last.size.width) * f64::from(last.size.height);
                let (width, height) = (f64::from(opening.film.0), f64::from(opening.film.1));
                let scale = (area / (width * height)).sqrt();
                PhysicalSize::new((width * scale) as u32, (height * scale) as u32)
            }
            (None, Some(monitor)) => {
                let side = |length: u32| (f64::from(length) * PART_OF_SCREEN) as u32;
                fit(opening.film, PhysicalSize::new(side(monitor.size().width), side(monitor.size().height)))
            }
            (None, None) => fit(opening.film, PhysicalSize::new(480, 270)),
        };
        let smallest = SMALLEST.to_physical::<u32>(scale);
        let size = PhysicalSize::new(size.width.max(smallest.width), size.height.max(smallest.height));
        let corner = last.and_then(|last| last.position).or_else(|| {
            let corner = monitor?.position();
            let room = crate::on_screen::geometry(browser)?.available_size;
            let margin = (MARGIN * scale) as i32;
            Some(PhysicalPosition::new(
                corner.x + (room.width - size.width as i32 - margin).max(0),
                corner.y + (room.height - size.height as i32 - margin).max(0),
            ))
        });
        let mut attributes = Window::default_attributes()
            .with_title(if title.is_empty() { "Small window" } else { title })
            .with_inner_size(size)
            .with_min_inner_size(SMALLEST)
            .with_decorations(false)
            .with_window_level(WindowLevel::AlwaysOnTop)
            // The user goes on with what they do.
            .with_active(false);
        if let Some(corner) = corner {
            attributes = attributes.with_position(corner);
        }
        #[cfg(windows)]
        {
            use winit::platform::windows::WindowAttributesExtWindows;
            attributes = attributes.with_skip_taskbar(true).with_undecorated_shadow(true);
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            use winit::platform::x11::{WindowAttributesExtX11, WindowType};
            let name = sanderling::flatpak::id().unwrap_or_else(|| crate::browser::APP_ID.into());
            attributes = attributes
                .with_name(name.clone(), name)
                .with_x11_window_type(vec![WindowType::Utility, WindowType::Normal]);
        }
        let window = event_loop.create_window(attributes)?;
        #[cfg(target_os = "macos")]
        show_on_all_spaces(&window);
        let context = WindowRenderingContext::new(
            event_loop.display_handle()?,
            window.window_handle()?,
            window.inner_size(),
        )
        .map_err(|error| crate::drawing::Failed(format!("{error:?}")))?;
        let context = Rc::new(context);
        let mut this = Self {
            page: opening.page,
            id: opening.id,
            events: opening.events,
            film: opening.film,
            is_paused: opening.is_paused,
            picture: None,
            unseen: 0,
            mouse: None,
            mouse_moved_at: Instant::now(),
            pressed: None,
            are_buttons_shown: false,
            resized_at: None,
            told: None,
            canvas: Canvas::new(context.clone()),
            context,
            window,
        };
        this.tell_size();
        this.window.request_redraw();
        Ok(this)
    }

    pub fn is(&self, window: WindowId) -> bool {
        self.window.id() == window
    }

    pub fn page(&self) -> WebViewId {
        self.page
    }

    pub fn is_of(&self, page: WebViewId, id: u64) -> bool {
        self.page == page && self.id == id
    }

    pub fn place(&self) -> Place {
        Place {
            position: self.window.outer_position().ok(),
            size: self.window.inner_size(),
        }
    }

    fn tell(&self, event: SmallWindowEvent) {
        let _ = self.events.send(event);
    }

    /// Says that it is gone. With `is_back_on_page`, the film goes on there.
    pub fn tell_closed(&self, is_back_on_page: bool) {
        self.tell(SmallWindowEvent::Closed(is_back_on_page));
    }

    fn tell_size(&mut self) {
        let size = self.window.inner_size();
        if size.width == 0 || size.height == 0 || self.told == Some(size) {
            return;
        }
        self.told = Some(size);
        let picture = fit(self.film, size);
        let scripts = size.to_logical::<u32>(self.window.scale_factor());
        self.tell(SmallWindowEvent::Resized(
            (picture.width, picture.height),
            (scripts.width, scripts.height),
        ));
    }

    /// Takes in what the page has sent. Returns whether the page wants it closed.
    pub fn take(&mut self, message: SmallWindowMessage) -> bool {
        match message {
            SmallWindowMessage::Open { .. }
            | SmallWindowMessage::Offer(_)
            | SmallWindowMessage::Withdraw => {}
            SmallWindowMessage::Close => return true,
            SmallWindowMessage::Paused(is_paused) => {
                self.is_paused = is_paused;
                if self.are_buttons_shown {
                    self.window.request_redraw();
                }
            }
            SmallWindowMessage::Picture(picture) => {
                if picture.film != self.film {
                    self.film = picture.film;
                    self.told = None;
                    self.tell_size();
                    self.resized_at = Some(Instant::now());
                }
                self.picture = Some(picture);
                self.unseen += 1;
                self.window.request_redraw();
            }
        }
        false
    }

    /// Does what was to be done by now, and says when to look again.
    pub fn tick(&mut self) -> Option<Instant> {
        let now = Instant::now();
        let mut next = None;
        if let Some(resized_at) = self.resized_at {
            if now < resized_at + SETTLED_AFTER {
                next = Some(resized_at + SETTLED_AFTER);
            } else {
                self.resized_at = None;
                let size = self.window.inner_size();
                let wanted = fit(self.film, size);
                // A pixel more or less is from rounding, and would go on for ever.
                if size.width.abs_diff(wanted.width) > 1 || size.height.abs_diff(wanted.height) > 1 {
                    let _ = self.window.request_inner_size(wanted);
                }
            }
        }
        if self.are_buttons_shown {
            if self.should_show_buttons() {
                next = next.into_iter().chain(self.hides_at()).min();
            } else {
                self.update_buttons();
            }
        }
        next
    }

    /// None while the buttons stay.
    fn hides_at(&self) -> Option<Instant> {
        let stays = self.mouse.is_some_and(|mouse| self.button(mouse).is_some());
        (!stays).then(|| self.mouse_moved_at + SHOWN_FOR)
    }

    fn should_show_buttons(&self) -> bool {
        self.mouse.is_some() && self.hides_at().is_none_or(|time| time > Instant::now())
    }

    fn update_buttons(&mut self) {
        let should_show = self.should_show_buttons();
        if self.are_buttons_shown != should_show {
            self.are_buttons_shown = should_show;
            self.window.request_redraw();
        }
    }

    /// The middle of each button and its radius.
    fn buttons(&self) -> [(Button, Circle); 3] {
        let size = self.window.inner_size();
        let (width, height) = (f64::from(size.width), f64::from(size.height));
        let scale = self.window.scale_factor();
        let from_edge = (BUTTON + 8.0) * scale;
        [
            (Button::Back, Circle::new((from_edge, from_edge), BUTTON * scale)),
            (Button::Close, Circle::new((width - from_edge, from_edge), BUTTON * scale)),
            (Button::Play, Circle::new((width / 2.0, height / 2.0), LARGE_BUTTON * scale)),
        ]
    }

    fn button(&self, mouse: Point) -> Option<Button> {
        let mut buttons = self.buttons().into_iter();
        let is_on = |circle: &Circle| (mouse - circle.center).hypot() <= circle.radius;
        buttons.find(|(_, circle)| is_on(circle)).map(|(button, _)| button)
    }

    /// The edge under the mouse. macOS has its own.
    fn edge(&self, mouse: Point) -> Option<ResizeDirection> {
        if cfg!(target_os = "macos") {
            return None;
        }
        edge(mouse, self.window.inner_size(), EDGE * self.window.scale_factor())
    }

    pub fn event(&mut self, event: WindowEvent) -> Outcome {
        match event {
            WindowEvent::CloseRequested => return Outcome::Close,
            WindowEvent::RedrawRequested => self.draw(),
            WindowEvent::Resized(size) => {
                if size.width > 0 && size.height > 0 {
                    self.context.resize(size);
                    self.resized_at = Some(Instant::now());
                    self.tell_size();
                    self.window.request_redraw();
                }
            }
            WindowEvent::ScaleFactorChanged { .. } => {
                self.told = None;
                self.tell_size();
            }
            WindowEvent::CursorMoved { position, .. } => {
                let mouse = Point::new(position.x, position.y);
                let size = self.window.inner_size();
                if !(0.0..f64::from(size.width)).contains(&mouse.x)
                    || !(0.0..f64::from(size.height)).contains(&mouse.y)
                {
                    // X11 says once where the mouse is although it is elsewhere.
                    self.mouse = None;
                    return Outcome::Nothing;
                }
                let before = self.mouse.replace(mouse);
                if before == Some(mouse) {
                    return Outcome::Nothing;
                }
                self.mouse_moved_at = Instant::now();
                let button = self.button(mouse);
                self.window.set_cursor(match (button, self.edge(mouse)) {
                    (Some(_), _) => CursorIcon::Pointer,
                    (None, Some(edge)) => edge.into(),
                    (None, None) => CursorIcon::Default,
                });
                if before.and_then(|before| self.button(before)) != button {
                    self.window.request_redraw();
                }
                self.update_buttons();
            }
            WindowEvent::CursorLeft { .. } => {
                self.mouse = None;
                self.update_buttons();
            }
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => {
                let button = self.mouse.and_then(|mouse| self.button(mouse));
                if state == ElementState::Released {
                    return match self.pressed.take().filter(|pressed| Some(*pressed) == button) {
                        Some(button) => self.press(button),
                        None => Outcome::Nothing,
                    };
                }
                self.pressed = button;
                if button.is_none() {
                    // The system takes over until the button is let go.
                    let _ = match self.mouse.and_then(|mouse| self.edge(mouse)) {
                        Some(edge) => self.window.drag_resize_window(edge),
                        None => self.window.drag_window(),
                    };
                }
            }
            WindowEvent::KeyboardInput {
                event: KeyEvent { logical_key, state: ElementState::Pressed, repeat: false, .. },
                is_synthetic: false,
                ..
            } => match logical_key {
                Key::Named(NamedKey::Space) => return self.press(Button::Play),
                Key::Named(NamedKey::Escape) => return Outcome::Close,
                Key::Named(NamedKey::Enter) => return Outcome::BackToTab,
                _ => {}
            },
            _ => {}
        }
        Outcome::Nothing
    }

    fn press(&mut self, button: Button) -> Outcome {
        match button {
            Button::Back => Outcome::BackToTab,
            Button::Close => Outcome::Close,
            Button::Play => {
                self.tell(SmallWindowEvent::PlayOrPause);
                Outcome::Nothing
            }
        }
    }

    fn draw(&mut self) {
        let size = self.window.inner_size();
        if size.width == 0 || size.height == 0 || self.context.make_current().is_err() {
            return;
        }
        let wanted = fit(self.film, size);
        // A line at the side that is only from rounding would be seen.
        let film = match size.width - wanted.width <= 2 && size.height - wanted.height <= 2 {
            true => size,
            false => wanted,
        };
        let left = (size.width - film.width) / 2;
        let top = (size.height - film.height) / 2;
        let whole = (0, 0, size.width as i32, size.height as i32);
        if self.are_buttons_shown {
            let area = Rect::from_origin_size(
                (f64::from(left), f64::from(top)),
                Size::new(film.width.into(), film.height.into()),
            );
            self.draw_with_buttons(size, area);
        } else {
            if film != size || self.picture.is_none() {
                self.canvas.fill_window(whole, Color::BLACK);
            }
            if let Some(picture) = &self.picture {
                let pixels = (picture.width, picture.height, &picture.pixels[..]);
                let area = (left as i32, top as i32, film.width as i32, film.height as i32);
                self.canvas.put(pixels, area);
            }
        }
        self.context.present();
        for _ in 0..std::mem::take(&mut self.unseen) {
            self.tell(SmallWindowEvent::Shown);
        }
    }

    fn draw_with_buttons(&mut self, size: PhysicalSize<u32>, film: Rect) {
        let scale = self.window.scale_factor();
        let over = self.mouse.and_then(|mouse| self.button(mouse));
        let buttons = self.buttons();
        let canvas = &mut self.canvas;
        let whole = Rect::new(0.0, 0.0, size.width.into(), size.height.into());
        canvas.begin(size.width, size.height);
        canvas.fill(&whole, Color::BLACK);
        if let Some(picture) = &self.picture {
            canvas.scaled_image(&Arc::new(pixmap(picture)), film);
        }
        canvas.fill(&whole, Color::from_rgba8(0, 0, 0, 90));
        for (button, circle) in buttons {
            let opacity = if over == Some(button) { 215 } else { 140 };
            canvas.fill(&circle, Color::from_rgba8(20, 20, 20, opacity));
            let at = |x: f64, y: f64| circle.center + vello_cpu::kurbo::Vec2::new(x, y) * scale;
            let mut lines = BezPath::new();
            match button {
                Button::Close => {
                    lines.move_to(at(-5.0, -5.0));
                    lines.line_to(at(5.0, 5.0));
                    lines.move_to(at(5.0, -5.0));
                    lines.line_to(at(-5.0, 5.0));
                }
                // An arrow back into a window.
                Button::Back => {
                    lines.move_to(at(0.0, -6.0));
                    lines.line_to(at(7.0, -6.0));
                    lines.line_to(at(7.0, 6.0));
                    lines.line_to(at(-7.0, 6.0));
                    lines.line_to(at(-7.0, 1.0));
                    lines.move_to(at(2.0, 2.0));
                    lines.line_to(at(-6.0, -6.0));
                    lines.move_to(at(-6.0, -1.5));
                    lines.line_to(at(-6.0, -6.0));
                    lines.line_to(at(-1.5, -6.0));
                }
                Button::Play if self.is_paused => {
                    let mut triangle = BezPath::new();
                    triangle.move_to(at(-6.0, -9.0));
                    triangle.line_to(at(10.0, 0.0));
                    triangle.line_to(at(-6.0, 9.0));
                    triangle.close_path();
                    canvas.fill(&triangle, Color::WHITE);
                }
                Button::Play => {
                    for left in [-7.5, 2.5] {
                        let bar = Rect::from_points(at(left, -8.5), at(left + 5.0, 8.5));
                        canvas.fill(&bar, Color::WHITE);
                    }
                }
            }
            canvas.stroke(&lines, 1.8 * scale, Color::WHITE);
        }
        canvas.finish();
        canvas.show(0, 0);
    }
}

/// The largest size with the shape of `film` that fits.
fn fit(film: (u32, u32), room: PhysicalSize<u32>) -> PhysicalSize<u32> {
    let (width, height) = (f64::from(film.0.max(1)), f64::from(film.1.max(1)));
    let scale = (f64::from(room.width) / width).min(f64::from(room.height) / height);
    let side = |length: f64, most: u32| ((length * scale).round() as u32).clamp(1, most.max(1));
    PhysicalSize::new(side(width, room.width), side(height, room.height))
}

fn edge(mouse: Point, size: PhysicalSize<u32>, wide: f64) -> Option<ResizeDirection> {
    let (west, north) = (mouse.x < wide, mouse.y < wide);
    let east = mouse.x >= f64::from(size.width) - wide;
    let south = mouse.y >= f64::from(size.height) - wide;
    Some(match (north, south, west, east) {
        (true, _, true, _) => ResizeDirection::NorthWest,
        (true, _, _, true) => ResizeDirection::NorthEast,
        (_, true, true, _) => ResizeDirection::SouthWest,
        (_, true, _, true) => ResizeDirection::SouthEast,
        (true, ..) => ResizeDirection::North,
        (_, true, ..) => ResizeDirection::South,
        (_, _, true, _) => ResizeDirection::West,
        (_, _, _, true) => ResizeDirection::East,
        _ => return None,
    })
}

fn pixmap(picture: &SmallPicture) -> Pixmap {
    // The browser only takes pictures whose sides fit.
    let mut pixmap = Pixmap::new(picture.width as u16, picture.height as u16);
    pixmap.data_as_u8_slice_mut().copy_from_slice(&picture.pixels);
    pixmap
}

/// Also above a program that fills the screen.
#[cfg(target_os = "macos")]
fn show_on_all_spaces(window: &Window) {
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2_app_kit::{NSView, NSWindow};
    use winit::raw_window_handle::RawWindowHandle;

    const CAN_JOIN_ALL_SPACES: usize = 1 << 0;
    const FULL_SCREEN_AUXILIARY: usize = 1 << 8;
    let Ok(RawWindowHandle::AppKit(handle)) = window.window_handle().map(|handle| handle.as_raw())
    else {
        return;
    };
    // SAFETY: the view is there as long as the window, and this is the main thread.
    let view: &NSView = unsafe { handle.ns_view.cast().as_ref() };
    let Some(window): Option<Retained<NSWindow>> = view.window() else {
        return;
    };
    // SAFETY: windows have this method, which takes a set of these bits.
    let _: () = unsafe {
        msg_send![&window, setCollectionBehavior: CAN_JOIN_ALL_SPACES | FULL_SCREEN_AUXILIARY]
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_shape_of_the_film() {
        let room = PhysicalSize::new(400, 400);
        assert_eq!(fit((1920, 1080), room), PhysicalSize::new(400, 225));
        assert_eq!(fit((1080, 1920), room), PhysicalSize::new(225, 400));
        assert_eq!(fit((16, 9), room), PhysicalSize::new(400, 225));
        assert_eq!(fit((8000, 1), room), PhysicalSize::new(400, 1));
        // Once it has the shape, it stays as it is.
        let fitted = fit((1920, 1080), PhysicalSize::new(477, 301));
        let again = fit((1920, 1080), fitted);
        assert!(again.width.abs_diff(fitted.width) <= 1 && again.height.abs_diff(fitted.height) <= 1);
    }

    #[test]
    fn finds_the_edges() {
        let at = |x, y| edge(Point::new(x, y), PhysicalSize::new(300, 200), 6.0);
        assert_eq!(at(150.0, 100.0), None);
        assert_eq!(at(1.0, 100.0), Some(ResizeDirection::West));
        assert_eq!(at(299.0, 199.0), Some(ResizeDirection::SouthEast));
        assert_eq!(at(299.0, 1.0), Some(ResizeDirection::NorthEast));
        assert_eq!(at(150.0, 199.0), Some(ResizeDirection::South));
    }
}
