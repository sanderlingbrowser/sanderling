//! Fingers and pens. On a page they are touches, which scroll, zoom and tap there. On everything
//! else the first finger is the mouse with its left button held.

use std::time::{Duration, Instant};

use servo::{
    DevicePoint, InputEvent, InputEventId, TouchEvent, TouchEventType, TouchId, TouchPointerType,
};
use winit::dpi::PhysicalPosition;
use winit::event::{ElementState, MouseButton, Touch, TouchPhase};

use super::{Browser, Pressed};

/// A finger that rests on the page for so long asks for the menu there.
const LONG_PRESS: Duration = Duration::from_millis(600);

/// How far it may slip meanwhile, in points.
const SLIP: f64 = 10.0;

/// What the fingers on the window do.
#[derive(Default)]
pub(super) struct Touching {
    /// The system's number of each finger on the page, and the page's.
    on_page: Vec<(u64, i32)>,
    /// The finger that is the mouse.
    mouse: Option<u64>,
    /// The only finger on the page, as long as it rests: where, and since when.
    rests: Option<(PhysicalPosition<f64>, Instant)>,
    /// Counts up, so that the page never takes a new finger for an old one.
    last: i32,
    /// Whether the press that is handled right now comes from a finger and not from the mouse.
    is_pressing: bool,
}

impl Touching {
    /// Whether the page hears of fingers, and so not of the mouse.
    pub(super) fn is_for_page(&self) -> bool {
        self.is_pressing || !self.on_page.is_empty()
    }

    fn add(&mut self, finger: u64) -> i32 {
        self.last = self.last.wrapping_add(1) & 0xffff;
        self.on_page.push((finger, self.last));
        self.last
    }

    fn of(&self, finger: u64) -> Option<i32> {
        let found = self.on_page.iter().find(|(number, _)| *number == finger);
        found.map(|(_, touch)| *touch)
    }

    fn remove(&mut self, finger: u64) {
        self.on_page.retain(|(number, _)| *number != finger);
    }

    /// Any finger does something. Returns whether that is the end of a tap: one finger that has not
    /// slipped.
    fn follow(&mut self, phase: TouchPhase, place: PhysicalPosition<f64>, slip: f64) -> bool {
        let Some((start, _)) = self.rests else {
            return false;
        };
        let is_near = (place.x - start.x).hypot(place.y - start.y) < slip;
        if phase != TouchPhase::Moved || !is_near {
            self.rests = None;
        }
        phase == TouchPhase::Ended && is_near
    }
}

/// Tells the engine how many fingers the computer's touch screen can tell apart, before the first
/// page. Pages ask for it, and many only offer swiping if there is one.
pub(super) fn look_for_touch_screen() {
    let points = touch_points().unwrap_or(0);
    servo::TOUCH_POINTS.store(points, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(windows)]
fn touch_points() -> Option<u8> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_DIGITIZER, SM_MAXIMUMTOUCHES,
    };

    // NID_INTEGRATED_TOUCH, NID_EXTERNAL_TOUCH, NID_READY
    const TOUCH: i32 = 0x1 | 0x2;
    const READY: i32 = 0x80;
    // Safety: these only read numbers.
    let (digitizer, touches) = unsafe {
        (
            GetSystemMetrics(SM_DIGITIZER),
            GetSystemMetrics(SM_MAXIMUMTOUCHES),
        )
    };
    (digitizer & TOUCH != 0 && digitizer & READY != 0)
        .then(|| touches.clamp(1, u8::MAX.into()) as u8)
}

#[cfg(target_os = "linux")]
fn touch_points() -> Option<u8> {
    // Linux tells everyone that there is such a device, but not how many fingers it knows.
    const USUAL: u8 = 10;
    let devices = std::fs::read_dir("/sys/class/input").ok()?;
    let has_one = devices.flatten().any(|device| {
        let read = |name| std::fs::read_to_string(device.path().join("device").join(name));
        let (Ok(properties), Ok(axes)) = (read("properties"), read("capabilities/abs")) else {
            return false;
        };
        is_touch_screen(&properties, &axes)
    });
    has_one.then_some(USUAL)
}

/// Whether what Linux says of an input device is that of a touch screen, and not of a touch pad or a
/// drawing tablet. Both texts are numbers of 64 bits, the last one has the lowest bits.
#[cfg(target_os = "linux")]
fn is_touch_screen(properties: &str, axes: &str) -> bool {
    const INPUT_PROP_DIRECT: u32 = 0x1;
    const ABS_MT_POSITION_X: u32 = 0x35;
    let has = |text: &str, bit: u32| {
        let last = text.split_whitespace().next_back();
        let bits = last.and_then(|word| u64::from_str_radix(word, 16).ok());
        bits.is_some_and(|bits| bits >> bit & 1 == 1)
    };
    has(properties, INPUT_PROP_DIRECT) && has(axes, ABS_MT_POSITION_X)
}

#[cfg(not(any(windows, target_os = "linux")))]
fn touch_points() -> Option<u8> {
    // No Mac has one.
    None
}

impl Browser {
    pub(super) fn touch(&mut self, touch: &Touch) {
        let place = touch.location;
        if !place.x.is_finite() || !place.y.is_finite() {
            return;
        }
        let is_mouse = self.touching.mouse == Some(touch.id);
        let on_page = self.touching.of(touch.id);
        let slip = SLIP * self.window.scale_factor();
        let is_tap = self.touching.follow(touch.phase, place, slip);
        match touch.phase {
            TouchPhase::Started if on_page.is_some() || is_mouse => {}
            TouchPhase::Started if !self.touching.on_page.is_empty() => {
                let finger = self.touching.add(touch.id);
                self.touch_page(TouchEventType::Down, finger, place);
            }
            // One more finger beside the one on a button.
            TouchPhase::Started if self.touching.mouse.is_some() || self.pressed.is_some() => {}
            TouchPhase::Started => self.put_down(touch.id, place),
            TouchPhase::Moved => match on_page {
                Some(finger) => {
                    self.touch_page(TouchEventType::Move, finger, place);
                }
                // A pen also says where it is above the screen.
                None if is_mouse || !self.touching.is_for_page() => self.mouse_moved(place),
                None => {}
            },
            TouchPhase::Ended | TouchPhase::Cancelled => {
                let is_cancelled = touch.phase == TouchPhase::Cancelled;
                if let Some(finger) = on_page {
                    let kind = match is_cancelled {
                        true => TouchEventType::Cancel,
                        false => TouchEventType::Up,
                    };
                    let event = self.touch_page(kind, finger, place);
                    // A tap is good for one window, as a click is, but no scroll is.
                    if let (true, Some(event)) = (is_tap, event) {
                        if let Some(page) = self.tabs.page() {
                            self.note_page_input(page.id());
                        }
                        self.tabs.note_page_input(event, true, None);
                    }
                    self.take_up(touch.id);
                } else if is_mouse {
                    // Nothing is where nobody can press, so a cancelled press does nothing.
                    self.mouse_moved(match is_cancelled {
                        true => PhysicalPosition::new(-1.0, -1.0),
                        false => place,
                    });
                    self.mouse_button(ElementState::Released, MouseButton::Left);
                    self.touching.mouse = None;
                    self.mouse_moved(PhysicalPosition::new(-1.0, -1.0));
                }
            }
        }
    }

    /// The first finger: whatever is there hears of a press. If that is the page, it hears of a
    /// touch instead.
    fn put_down(&mut self, id: u64, place: PhysicalPosition<f64>) {
        self.touching.is_pressing = true;
        self.mouse_moved(place);
        self.mouse_button(ElementState::Pressed, MouseButton::Left);
        self.touching.is_pressing = false;
        if self.pressed == Some(Pressed::Page) && self.start_page.is_none() {
            let finger = self.touching.add(id);
            self.touch_page(TouchEventType::Down, finger, place);
            self.touching.rests = Some((place, Instant::now()));
        } else {
            self.touching.mouse = Some(id);
        }
    }

    /// Opens the menu where a finger has rested long enough, as the right button does. Returns when to
    /// look again.
    pub(super) fn look_for_long_press(&mut self) -> Option<Instant> {
        let (place, since) = self.touching.rests?;
        let end = since + LONG_PRESS;
        if Instant::now() < end {
            return Some(end);
        }
        // To the page the finger is gone.
        self.release();
        self.mouse_moved(place);
        self.mouse_button(ElementState::Pressed, MouseButton::Right);
        self.mouse_button(ElementState::Released, MouseButton::Right);
        None
    }

    fn take_up(&mut self, id: u64) {
        self.touching.remove(id);
        if self.touching.on_page.is_empty() {
            self.touching.is_pressing = true;
            self.mouse_button(ElementState::Released, MouseButton::Left);
            self.mouse_moved(PhysicalPosition::new(-1.0, -1.0));
            self.touching.is_pressing = false;
        }
    }

    fn touch_page(
        &self,
        kind: TouchEventType,
        finger: i32,
        place: PhysicalPosition<f64>,
    ) -> Option<InputEventId> {
        let page = self.tabs.page()?;
        let window = DevicePoint::new(place.x as f32, place.y as f32);
        let point = self.tabs.on_page(window).into();
        let touch = TouchEvent::new(kind, TouchId(finger), point, TouchPointerType::Touch);
        Some(page.notify_input_event(InputEvent::Touch(touch)))
    }

    /// The window hears no more of the fingers that are on it now.
    pub(super) fn forget_fingers(&mut self) {
        self.cancel_touches();
        self.touching.mouse = None;
    }

    /// The fingers on the page mean nothing any more, as something has opened above it.
    pub(super) fn cancel_touches(&mut self) {
        self.touching.rests = None;
        for (_, finger) in std::mem::take(&mut self.touching.on_page) {
            self.touch_page(
                TouchEventType::Cancel,
                finger,
                PhysicalPosition::new(0.0, 0.0),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_finger_that_stays_taps() {
        let at = |y: f64| PhysicalPosition::new(50.0, y);
        let ends_as_tap = |steps: &[(TouchPhase, f64)]| {
            let mut touching = Touching {
                rests: Some((at(100.0), Instant::now())),
                ..Touching::default()
            };
            let all = steps
                .iter()
                .map(|(phase, y)| touching.follow(*phase, at(*y), SLIP));
            all.last() == Some(true)
        };
        use TouchPhase::{Cancelled, Ended, Moved, Started};
        assert!(ends_as_tap(&[(Ended, 100.0)]));
        assert!(ends_as_tap(&[(Moved, 104.0), (Ended, 103.0)]));
        // A scroll, also one that comes back, and one of which only the end is heard.
        assert!(!ends_as_tap(&[(Moved, 40.0), (Ended, 40.0)]));
        assert!(!ends_as_tap(&[(Moved, 40.0), (Ended, 100.0)]));
        assert!(!ends_as_tap(&[(Ended, 40.0)]));
        // A second finger.
        assert!(!ends_as_tap(&[(Started, 200.0), (Ended, 100.0)]));
        assert!(!ends_as_tap(&[(Cancelled, 100.0)]));
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn touch_pads_are_no_touch_screens() {
        // A screen, a touch pad, a mouse and a pen tablet, as Linux describes them.
        assert!(is_touch_screen("2\n", "273800000000003\n"));
        assert!(!is_touch_screen("5\n", "2e0800000000003\n"));
        assert!(!is_touch_screen("0\n", "0\n"));
        assert!(!is_touch_screen("3\n", "1000d000003\n"));
        assert!(!is_touch_screen("", ""));
    }
}
