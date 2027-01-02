/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;

use dom_struct::dom_struct;
use embedder_traits::MouseButton;
use euclid::Point2D;
use js::context::JSContext;
use js::rust::HandleObject;
use keyboard_types::Modifiers;
use script_bindings::cell::DomRefCell;
use script_bindings::domstring::TracedDOMString;
use script_bindings::reflector::reflect_dom_object_with_proto;
use script_bindings::root::DomSlice;
use script_traits::MouseButtons;
use style::Atom;
use style_traits::CSSPixel;

use crate::dom::bindings::codegen::Bindings::MouseEventBinding::MouseEventMethods;
use crate::dom::bindings::codegen::Bindings::PointerEventBinding::{
    PointerEventInit, PointerEventMethods,
};
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::event::{Event, EventBubbles, EventCancelable};
use crate::dom::eventtarget::EventTarget;
use crate::dom::mouseevent::MouseEvent;
use crate::dom::window::Window;

/// <https://w3c.github.io/pointerevents/#dom-pointerevent-pointerid>
#[derive(Clone, Copy, MallocSizeOf, PartialEq)]
pub(crate) enum PointerId {
    NonPointerDevice = -1,
    Mouse,
}

#[dom_struct]
pub(crate) struct PointerEvent {
    mouseevent: MouseEvent,
    pointer_id: Cell<i32>,
    width: Cell<f64>,
    height: Cell<f64>,
    pressure: Cell<f32>,
    tangential_pressure: Cell<f32>,
    tilt_x: Cell<i32>,
    tilt_y: Cell<i32>,
    twist: Cell<i32>,
    altitude_angle: Cell<f64>,
    azimuth_angle: Cell<f64>,
    pointer_type: DomRefCell<TracedDOMString>,
    is_primary: Cell<bool>,
    /// Sanderling: 0 unless a script made this, as nothing tells one pen from another.
    persistent_device_id: Cell<i32>,
    coalesced_events: DomRefCell<Vec<Dom<PointerEvent>>>,
    predicted_events: DomRefCell<Vec<Dom<PointerEvent>>>,
}

impl PointerEvent {
    fn new_inherited() -> PointerEvent {
        PointerEvent {
            mouseevent: MouseEvent::new_inherited(),
            pointer_id: Cell::new(0),
            width: Cell::new(0.),
            height: Cell::new(0.),
            pressure: Cell::new(0.),
            tangential_pressure: Cell::new(0.),
            tilt_x: Cell::new(0),
            tilt_y: Cell::new(0),
            twist: Cell::new(0),
            altitude_angle: Cell::new(0.),
            azimuth_angle: Cell::new(0.),
            pointer_type: DomRefCell::new(DOMString::new().traced()),
            is_primary: Cell::new(false),
            persistent_device_id: Cell::new(0),
            coalesced_events: DomRefCell::new(Vec::new()),
            predicted_events: DomRefCell::new(Vec::new()),
        }
    }

    fn new_uninitialized_with_proto(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
    ) -> DomRoot<PointerEvent> {
        reflect_dom_object_with_proto(cx, Box::new(PointerEvent::new_inherited()), window, proto)
    }

    #[expect(clippy::too_many_arguments)]
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        event_type: Atom,
        can_bubble: EventBubbles,
        cancelable: EventCancelable,
        view: Option<&Window>,
        detail: i32,
        screen_point: Point2D<f64, CSSPixel>,
        client_point: Point2D<f64, CSSPixel>,
        page_point: Point2D<f64, CSSPixel>,
        modifiers: Modifiers,
        button: MouseButton,
        buttons: MouseButtons,
        related_target: Option<&EventTarget>,
        point_in_target: Option<Point2D<f32, CSSPixel>>,
        pointer_id: i32,
        width: f64,
        height: f64,
        pressure: f32,
        tangential_pressure: f32,
        tilt_x: i32,
        tilt_y: i32,
        twist: i32,
        altitude_angle: f64,
        azimuth_angle: f64,
        pointer_type: DOMString,
        is_primary: bool,
        coalesced_events: &[&PointerEvent],
        predicted_events: &[&PointerEvent],
    ) -> DomRoot<PointerEvent> {
        Self::new_with_proto(
            cx,
            window,
            None,
            event_type,
            can_bubble,
            cancelable,
            view,
            detail,
            screen_point,
            client_point,
            page_point,
            modifiers,
            button,
            buttons,
            related_target,
            point_in_target,
            pointer_id,
            width,
            height,
            pressure,
            tangential_pressure,
            tilt_x,
            tilt_y,
            twist,
            altitude_angle,
            azimuth_angle,
            pointer_type,
            is_primary,
            coalesced_events,
            predicted_events,
        )
    }

    #[expect(clippy::too_many_arguments)]
    fn new_with_proto(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        event_type: Atom,
        can_bubble: EventBubbles,
        cancelable: EventCancelable,
        view: Option<&Window>,
        detail: i32,
        screen_point: Point2D<f64, CSSPixel>,
        client_point: Point2D<f64, CSSPixel>,
        page_point: Point2D<f64, CSSPixel>,
        modifiers: Modifiers,
        button: MouseButton,
        buttons: MouseButtons,
        related_target: Option<&EventTarget>,
        point_in_target: Option<Point2D<f32, CSSPixel>>,
        pointer_id: i32,
        width: f64,
        height: f64,
        pressure: f32,
        tangential_pressure: f32,
        tilt_x: i32,
        tilt_y: i32,
        twist: i32,
        altitude_angle: f64,
        azimuth_angle: f64,
        pointer_type: DOMString,
        is_primary: bool,
        coalesced_events: &[&PointerEvent],
        predicted_events: &[&PointerEvent],
    ) -> DomRoot<PointerEvent> {
        let ev = PointerEvent::new_uninitialized_with_proto(cx, window, proto);
        ev.mouseevent.initialize_mouse_event(
            event_type,
            can_bubble,
            cancelable,
            view,
            detail,
            screen_point,
            client_point,
            page_point,
            modifiers,
            button,
            buttons,
            related_target,
            point_in_target,
        );
        ev.pointer_id.set(pointer_id);
        ev.width.set(width);
        ev.height.set(height);
        ev.pressure.set(pressure);
        ev.tangential_pressure.set(tangential_pressure);
        ev.tilt_x.set(tilt_x);
        ev.tilt_y.set(tilt_y);
        ev.twist.set(twist);
        ev.altitude_angle.set(altitude_angle);
        ev.azimuth_angle.set(azimuth_angle);
        *ev.pointer_type.safe_borrow_mut(cx.no_gc()) = pointer_type.traced();
        ev.is_primary.set(is_primary);
        *ev.coalesced_events.safe_borrow_mut(cx.no_gc()) = coalesced_events
            .iter()
            .map(|&event| Dom::from_ref(event))
            .collect();
        *ev.predicted_events.safe_borrow_mut(cx.no_gc()) = predicted_events
            .iter()
            .map(|&event| Dom::from_ref(event))
            .collect();
        ev
    }
}

/// Sanderling: how a pen is held can be said in two ways. Who gives one of them gets both.
/// <https://w3c.github.io/pointerevents/#converting-between-tiltx-tilty-and-altitudeangle-azimuthangle>
fn angles(
    tilt_x: Option<i32>,
    tilt_y: Option<i32>,
    altitude: Option<f64>,
    azimuth: Option<f64>,
) -> (i32, i32, f64, f64) {
    use std::f64::consts::{PI, TAU};

    let has_tilt = tilt_x.is_some() || tilt_y.is_some();
    let has_angles = altitude.is_some() || azimuth.is_some();
    let (tilt_x, tilt_y) = (tilt_x.unwrap_or(0), tilt_y.unwrap_or(0));
    let (altitude, azimuth) = (altitude.unwrap_or(PI / 2.0), azimuth.unwrap_or(0.0));
    match (has_tilt, has_angles) {
        (true, false) => {
            let (altitude, azimuth) = angles_from_tilt(tilt_x, tilt_y);
            (tilt_x, tilt_y, altitude, azimuth)
        },
        (false, true) => {
            let (x, y) = if altitude == 0.0 {
                // The pen lies on the surface.
                let side = |part: f64| match part {
                    part if part > 1e-9 => PI / 2.0,
                    part if part < -1e-9 => -PI / 2.0,
                    _ => 0.0,
                };
                (side(azimuth.cos()), side(azimuth.sin()))
            } else {
                let slope = altitude.tan();
                (
                    (azimuth.cos() / slope).atan(),
                    (azimuth.sin() / slope).atan(),
                )
            };
            let degrees = |angle: f64| (angle * 360.0 / TAU).round() as i32;
            (degrees(x), degrees(y), altitude, azimuth)
        },
        _ => (tilt_x, tilt_y, altitude, azimuth),
    }
}

fn angles_from_tilt(tilt_x: i32, tilt_y: i32) -> (f64, f64) {
    use std::f64::consts::{PI, TAU};

    let (x, y) = (
        tilt_x as f64 * PI / 180.0,
        tilt_y as f64 * PI / 180.0,
    );
    let azimuth = if tilt_x == 0 {
        match tilt_y {
            0 => 0.0,
            1.. => PI / 2.0,
            _ => 3.0 * PI / 2.0,
        }
    } else if tilt_y == 0 {
        if tilt_x < 0 { PI } else { 0.0 }
    } else if tilt_x.abs() == 90 || tilt_y.abs() == 90 {
        0.0
    } else {
        let azimuth = y.tan().atan2(x.tan());
        if azimuth < 0.0 { azimuth + TAU } else { azimuth }
    };
    let altitude = if tilt_x.abs() == 90 || tilt_y.abs() == 90 {
        0.0
    } else if tilt_x == 0 {
        PI / 2.0 - y.abs()
    } else if tilt_y == 0 {
        PI / 2.0 - x.abs()
    } else {
        (1.0 / (x.tan().powi(2) + y.tan().powi(2)).sqrt()).atan()
    };
    (altitude, azimuth)
}

impl PointerEventMethods<crate::DomTypeHolder> for PointerEvent {
    /// <https://w3c.github.io/pointerevents/#dom-pointerevent-constructor>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        event_type: DOMString,
        init: &PointerEventInit,
    ) -> DomRoot<PointerEvent> {
        let bubbles = EventBubbles::from(init.parent.parent.parent.parent.bubbles);
        let cancelable = EventCancelable::from(init.parent.parent.parent.parent.cancelable);
        let scroll_offset = window.scroll_offset(cx);
        let page_point = Point2D::new(
            (scroll_offset.x as i32) as f64 + *init.parent.clientX,
            (scroll_offset.y as i32) as f64 + *init.parent.clientY,
        );
        let (tilt_x, tilt_y, altitude_angle, azimuth_angle) = angles(
            init.tiltX,
            init.tiltY,
            init.altitudeAngle.map(|angle| *angle),
            init.azimuthAngle.map(|angle| *angle),
        );
        let event = PointerEvent::new_with_proto(
            cx,
            window,
            proto,
            event_type.into(),
            bubbles,
            cancelable,
            init.parent.parent.parent.view.as_deref(),
            init.parent.parent.parent.detail,
            Point2D::new(*init.parent.screenX, *init.parent.screenY),
            Point2D::new(*init.parent.clientX, *init.parent.clientY),
            page_point,
            init.parent.parent.modifiers(),
            init.parent.button.into(),
            MouseButtons::from_bits_retain(init.parent.buttons),
            init.parent.relatedTarget.as_deref(),
            None,
            init.pointerId,
            *init.width,
            *init.height,
            *init.pressure,
            *init.tangentialPressure,
            tilt_x,
            tilt_y,
            init.twist,
            altitude_angle,
            azimuth_angle,
            init.pointerType.clone(),
            init.isPrimary,
            init.coalescedEvents.as_ref_slice(),
            init.predictedEvents.as_ref_slice(),
        );
        event
            .mouseevent
            .set_movement((*init.parent.movementX, *init.parent.movementY));
        event.persistent_device_id.set(init.persistentDeviceId);
        event
    }

    /// <https://w3c.github.io/pointerevents/#dom-pointerevent-pointerid>
    fn PointerId(&self) -> i32 {
        self.pointer_id.get()
    }

    /// <https://w3c.github.io/pointerevents/#dom-pointerevent-width>
    fn Width(&self) -> Finite<f64> {
        Finite::wrap(self.width.get())
    }

    /// <https://w3c.github.io/pointerevents/#dom-pointerevent-height>
    fn Height(&self) -> Finite<f64> {
        Finite::wrap(self.height.get())
    }

    /// <https://w3c.github.io/pointerevents/#dom-pointerevent-pressure>
    fn Pressure(&self) -> Finite<f32> {
        Finite::wrap(self.pressure.get())
    }

    /// <https://w3c.github.io/pointerevents/#dom-pointerevent-tangentialpressure>
    fn TangentialPressure(&self) -> Finite<f32> {
        Finite::wrap(self.tangential_pressure.get())
    }

    /// <https://w3c.github.io/pointerevents/#dom-pointerevent-tiltx>
    fn TiltX(&self) -> i32 {
        self.tilt_x.get()
    }

    /// <https://w3c.github.io/pointerevents/#dom-pointerevent-tilty>
    fn TiltY(&self) -> i32 {
        self.tilt_y.get()
    }

    /// <https://w3c.github.io/pointerevents/#dom-pointerevent-twist>
    fn Twist(&self) -> i32 {
        self.twist.get()
    }

    /// <https://w3c.github.io/pointerevents/#dom-pointerevent-altitudeangle>
    fn AltitudeAngle(&self) -> Finite<f64> {
        Finite::wrap(self.altitude_angle.get())
    }

    /// <https://w3c.github.io/pointerevents/#dom-pointerevent-azimuthangle>
    fn AzimuthAngle(&self) -> Finite<f64> {
        Finite::wrap(self.azimuth_angle.get())
    }

    /// <https://w3c.github.io/pointerevents/#dom-pointerevent-pointertype>
    fn PointerType(&self) -> DOMString {
        self.pointer_type.borrow().clone().root()
    }

    /// <https://w3c.github.io/pointerevents/#dom-pointerevent-persistentdeviceid>
    fn PersistentDeviceId(&self) -> i32 {
        self.persistent_device_id.get()
    }

    /// <https://w3c.github.io/pointerevents/#dom-pointerevent-isprimary>
    fn IsPrimary(&self) -> bool {
        self.is_primary.get()
    }

    /// <https://w3c.github.io/pointerevents/#dom-pointerevent-getcoalescedevents>
    fn GetCoalescedEvents(&self) -> Vec<DomRoot<PointerEvent>> {
        // Sanderling: the list of a real movement is never empty. Without others it has the event.
        if self.coalesced_events.borrow().is_empty() &&
            self.IsTrusted() &&
            &*self.upcast::<Event>().type_() == "pointermove"
        {
            return vec![DomRoot::from_ref(self)];
        }
        self.coalesced_events
            .borrow()
            .iter()
            .map(|event| event.as_rooted())
            .collect()
    }

    /// <https://w3c.github.io/pointerevents/#dom-pointerevent-getpredictedevents>
    fn GetPredictedEvents(&self) -> Vec<DomRoot<PointerEvent>> {
        self.predicted_events
            .borrow()
            .iter()
            .map(|event| event.as_rooted())
            .collect()
    }

    /// <https://dom.spec.whatwg.org/#dom-event-istrusted>
    fn IsTrusted(&self) -> bool {
        self.mouseevent.IsTrusted()
    }
}
