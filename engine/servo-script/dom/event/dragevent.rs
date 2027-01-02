/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: The user can drag files from other programs onto a page. Nothing on a page can be
//! dragged yet.

use dom_struct::dom_struct;
use embedder_traits::MouseButton;
use euclid::Point2D;
use js::context::JSContext;
use js::rust::HandleObject;
use keyboard_types::Modifiers;
use script_bindings::reflector::reflect_dom_object_with_proto;
use script_traits::MouseButtons;
use style::Atom;
use style_traits::CSSPixel;

use crate::dom::bindings::codegen::Bindings::DragEventBinding::{DragEventInit, DragEventMethods};
use crate::dom::bindings::codegen::Bindings::MouseEventBinding::MouseEventMethods;
use crate::dom::bindings::error::Fallible;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::datatransfer::DataTransfer;
use crate::dom::event::{Event, EventBubbles, EventCancelable};
use crate::dom::eventtarget::EventTarget;
use crate::dom::mouseevent::MouseEvent;
use crate::dom::window::Window;

/// <https://html.spec.whatwg.org/multipage/#dragevent>
#[dom_struct]
pub(crate) struct DragEvent {
    mouseevent: MouseEvent,
    data_transfer: MutNullableDom<DataTransfer>,
}

impl DragEvent {
    /// An event for something that the user does.
    pub(crate) fn new_for_platform(
        cx: &mut JSContext,
        window: &Window,
        event_type: Atom,
        is_cancelable: bool,
        place: DragPlace,
        related_target: Option<&EventTarget>,
        data_transfer: &DataTransfer,
    ) -> DomRoot<DragEvent> {
        let event = reflect_dom_object_with_proto(
            cx,
            Box::new(DragEvent {
                mouseevent: MouseEvent::new_inherited(),
                data_transfer: MutNullableDom::new(Some(data_transfer)),
            }),
            window,
            None,
        );
        event.upcast::<MouseEvent>().initialize_mouse_event(
            event_type,
            EventBubbles::Bubbles,
            EventCancelable::from(is_cancelable),
            Some(window),
            0,
            place.screen.to_f64(),
            place.client.to_f64(),
            place.page.to_f64(),
            place.modifiers,
            MouseButton::Primary,
            MouseButtons::empty(),
            related_target,
            None,
        );
        event.upcast::<Event>().set_trusted(true);
        event.upcast::<Event>().set_composed(true);
        event
    }
}

/// Where the mouse is while something is dragged, and which keys are held.
#[derive(Clone, Copy, MallocSizeOf)]
pub(crate) struct DragPlace {
    pub(crate) screen: Point2D<i32, CSSPixel>,
    pub(crate) client: Point2D<i32, CSSPixel>,
    pub(crate) page: Point2D<i32, CSSPixel>,
    pub(crate) modifiers: Modifiers,
}

impl DragEventMethods<crate::DomTypeHolder> for DragEvent {
    /// <https://html.spec.whatwg.org/multipage/#dragevent>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        event_type: DOMString,
        init: &DragEventInit,
    ) -> Fallible<DomRoot<DragEvent>> {
        let event = reflect_dom_object_with_proto(
            cx,
            Box::new(DragEvent {
                mouseevent: MouseEvent::new_inherited(),
                data_transfer: MutNullableDom::new(init.dataTransfer.as_deref()),
            }),
            window,
            proto,
        );

        let mouse = &init.parent;
        let ui = &mouse.parent.parent;
        let scroll_offset = window.scroll_offset(cx);
        let client_point = Point2D::<f64, CSSPixel>::new(*mouse.clientX, *mouse.clientY);
        event.upcast::<MouseEvent>().initialize_mouse_event(
            event_type.into(),
            EventBubbles::from(ui.parent.bubbles),
            EventCancelable::from(ui.parent.cancelable),
            ui.view.as_deref(),
            ui.detail,
            Point2D::new(*mouse.screenX, *mouse.screenY),
            client_point,
            Point2D::new(
                (scroll_offset.x as i32) as f64 + client_point.x,
                (scroll_offset.y as i32) as f64 + client_point.y,
            ),
            mouse.parent.modifiers(),
            mouse.button.into(),
            MouseButtons::from_bits_retain(mouse.buttons),
            mouse.relatedTarget.as_deref(),
            None,
        );
        Ok(event)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-dragevent-datatransfer>
    fn GetDataTransfer(&self) -> Option<DomRoot<DataTransfer>> {
        self.data_transfer.get()
    }

    /// <https://dom.spec.whatwg.org/#dom-event-istrusted>
    fn IsTrusted(&self) -> bool {
        self.mouseevent.IsTrusted()
    }
}
