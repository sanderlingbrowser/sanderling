//! The window of `--show`, where a person can watch what an agent does, help it by signing in, and
//! stop it by closing the window.

use std::cell::{Cell, RefCell};
use std::error::Error;
use std::rc::Rc;
use std::time::Duration;

use sanderling::NAME;
use sanderling::pop_ups::is_press;
use servo::{
    DevicePoint, InputEvent, InputEventId, MouseButtonAction, MouseButtonEvent, MouseLeftViewportEvent,
    MouseMoveEvent, RenderingContext, WheelDelta, WheelEvent, WebView, WheelMode, WindowRenderingContext,
};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::keyboard::ModifiersState;
use winit::platform::pump_events::EventLoopExtPumpEvents;
use winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use winit::window::{Window, WindowId};

use crate::browser::left_monitor_position;
use crate::drawing::Failed;
use crate::keys;

/// How far one notch of the mouse wheel scrolls.
const NOTCH: f64 = 100.0;

/// What the window shows.
pub trait Shown {
    /// Who controls the page, for the title.
    const WHO: &str;

    fn page(&self) -> Option<WebView>;

    fn is_frame_ready(&self) -> &Cell<bool>;

    fn scale(&self) -> f32;

    fn set_scale(&self, scale: f32);

    /// The person has pressed or let go of something.
    fn note_input(&self, _: InputEventId, _is_down: bool) {}
}

pub struct AgentWindow {
    event_loop: RefCell<EventLoop<()>>,
    state: RefCell<State>,
    pub window: Rc<Window>,
    pub context: Rc<WindowRenderingContext>,
}

#[derive(Default)]
struct State {
    is_on_left_monitor: bool,
    size: (f64, f64),
    window: Option<Rc<Window>>,
    failure: Option<Box<dyn Error>>,
    /// What has happened since they were last handled.
    events: Vec<WindowEvent>,
    title: String,
    modifiers: ModifiersState,
    cursor: DevicePoint,
}

impl ApplicationHandler<()> for State {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let open = || -> Result<Window, Box<dyn Error>> {
            let mut attributes = Window::default_attributes()
                .with_title(NAME)
                .with_inner_size(LogicalSize::new(self.size.0, self.size.1))
                // The person is most likely typing somewhere else.
                .with_active(false);
            if self.is_on_left_monitor {
                attributes = attributes
                    .with_visible(false)
                    .with_position(left_monitor_position(event_loop)?);
            }
            let window = event_loop.create_window(attributes)?;
            window.set_visible(true);
            Ok(window)
        };
        match open() {
            Ok(window) => self.window = Some(Rc::new(window)),
            Err(error) => self.failure = Some(error),
        }
    }

    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        self.events.push(event);
    }
}

impl AgentWindow {
    pub fn open(size: (f64, f64), is_on_left_monitor: bool) -> Result<Self, Box<dyn Error>> {
        let mut event_loop = EventLoop::<()>::with_user_event().build()?;
        let mut state = State {
            is_on_left_monitor,
            size,
            ..State::default()
        };
        // The first times only start the event loop on some systems.
        for _ in 0..100 {
            event_loop.pump_app_events(Some(Duration::from_millis(10)), &mut state);
            if state.window.is_some() || state.failure.is_some() {
                break;
            }
        }
        if let Some(error) = state.failure.take() {
            return Err(error);
        }
        let window = state.window.clone().ok_or("the window did not open")?;
        let context = WindowRenderingContext::new(
            event_loop.display_handle()?,
            window.window_handle()?,
            window.inner_size(),
        )
        .map_err(|error| Failed(format!("{error:?}")))?;
        context
            .make_current()
            .map_err(|error| format!("could not draw to the window: {error:?}"))?;
        Ok(Self {
            event_loop: event_loop.into(),
            state: state.into(),
            window,
            context: Rc::new(context),
        })
    }

    pub fn waker(&self) -> EventLoopProxy<()> {
        self.event_loop.borrow().create_proxy()
    }

    /// Waits for something to happen, but not longer than `limit`, and hands it to the page.
    /// Returns whether the person has closed the window.
    pub fn turn(&self, limit: Duration, pages: &impl Shown) -> bool {
        let events = {
            let mut state = self.state.borrow_mut();
            let mut event_loop = self.event_loop.borrow_mut();
            event_loop.pump_app_events(Some(limit), &mut *state);
            std::mem::take(&mut state.events)
        };
        let mut is_closed = false;
        for event in events {
            match event {
                WindowEvent::CloseRequested | WindowEvent::Destroyed => is_closed = true,
                event => self.handle(event, pages),
            }
        }
        is_closed
    }

    fn handle(&self, event: WindowEvent, pages: &impl Shown) {
        let mut state = self.state.borrow_mut();
        let page = pages.page();
        let input = match event {
            WindowEvent::Resized(size) => {
                if size.width > 0 && size.height > 0 && self.context.make_current().is_ok() {
                    self.context.resize(size);
                    if let Some(page) = page {
                        page.resize(size);
                    }
                    pages.is_frame_ready().set(true);
                }
                return;
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                return pages.set_scale(scale_factor as f32);
            }
            WindowEvent::RedrawRequested => return pages.is_frame_ready().set(true),
            WindowEvent::ModifiersChanged(modifiers) => {
                state.modifiers = modifiers.state();
                return;
            }
            WindowEvent::CursorMoved { position, .. } => {
                state.cursor = DevicePoint::new(position.x as f32, position.y as f32);
                InputEvent::MouseMove(MouseMoveEvent::new(state.cursor.into()))
            }
            WindowEvent::CursorLeft { .. } => {
                InputEvent::MouseLeftViewport(MouseLeftViewportEvent::default())
            }
            WindowEvent::MouseInput {
                state: button_state,
                button,
                ..
            } => InputEvent::MouseButton(MouseButtonEvent::new(
                match button_state {
                    ElementState::Pressed => MouseButtonAction::Down,
                    ElementState::Released => MouseButtonAction::Up,
                },
                keys::mouse_button(button),
                state.cursor.into(),
            )),
            WindowEvent::MouseWheel { delta, .. } => {
                let (x, y) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => {
                        let notch = NOTCH * f64::from(pages.scale());
                        (f64::from(x) * notch, f64::from(y) * notch)
                    }
                    MouseScrollDelta::PixelDelta(delta) => (delta.x, delta.y),
                };
                let delta = WheelDelta {
                    x,
                    y,
                    z: 0.0,
                    mode: WheelMode::DeltaPixel,
                };
                InputEvent::Wheel(WheelEvent::new(
                    delta,
                    state.cursor.into(),
                    keys::modifiers(state.modifiers),
                ))
            }
            WindowEvent::KeyboardInput {
                event,
                is_synthetic: false,
                ..
            } => InputEvent::Keyboard(keys::keyboard_event(&event, state.modifiers)),
            _ => return,
        };
        if let Some(page) = page {
            let is_down = is_press(&input);
            let id = page.notify_input_event(input);
            // A click of the person can open a tab too.
            if let Some(is_down) = is_down {
                pages.note_input(id, is_down);
            }
        }
    }

    /// Draws the page, and says in the title whose window this is.
    pub fn draw<S: Shown>(&self, pages: &S) {
        let page = pages.page();
        let name = page.as_ref().and_then(|page| page.page_title());
        // First, so that a long title of a page cannot push it out.
        let title = format!(
            "{NAME} · {} controls this window, close it to stop · {}",
            S::WHO,
            name.unwrap_or_default().chars().take(80).collect::<String>()
        );
        let mut state = self.state.borrow_mut();
        if state.title != title {
            self.window.set_title(&title);
            state.title = title;
        }
        if !pages.is_frame_ready().take() || self.context.make_current().is_err() {
            return;
        }
        self.context.prepare_for_rendering();
        if let Some(page) = page {
            page.paint();
        }
        self.window.pre_present_notify();
        self.context.present();
    }
}
