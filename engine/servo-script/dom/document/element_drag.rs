/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: dragging a part of a page to another place on the same page.
//!
//! <https://html.spec.whatwg.org/multipage/#drag-and-drop-processing-model>
//!
//! Missing: dragging selected text, dragging to other frames, windows and programs, a picture of
//! what is dragged beside the mouse, and `dragover` while the mouse rests.

use std::cell::{Cell, RefCell};

use embedder_traits::Cursor;
use euclid::Point2D;
use js::context::JSContext;
use script_bindings::codegen::GenericBindings::DataTransferBinding::DataTransferMethods;
use script_bindings::codegen::GenericBindings::EventBinding::EventMethods;
use script_bindings::inheritance::Castable;
use style_traits::CSSPixel;
use stylo_atoms::Atom;

use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::datatransfer::DataTransfer;
use crate::dom::dragevent::{DragEvent, DragPlace};
use crate::dom::element::Element;
use crate::dom::event::Event;
use crate::dom::html::form_controls::htmlinputelement::HTMLInputElement;
use crate::dom::html::htmlanchorelement::HTMLAnchorElement;
use crate::dom::html::htmlelement::HTMLElement;
use crate::dom::html::htmlimageelement::HTMLImageElement;
use crate::dom::html::htmlselectelement::HTMLSelectElement;
use crate::dom::html::htmltextareaelement::HTMLTextAreaElement;
use crate::dom::html::typing_hints::is_draggable;
use crate::dom::iterators::ShadowIncluding;
use crate::dom::links::htmlhyperlinkelementutils::HyperlinkElementTraits;
use crate::dom::node::Node;
use crate::dom::window::Window;
use crate::drag::drag_data_store::{DragDataStore, Mode};

/// How far the mouse has to go before a press becomes a drag, in CSS pixels, as in Chrome.
const DRAG_DISTANCE: f32 = 4.;

/// What is dragged, or would be if the mouse moved.
#[derive(Default, JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct ElementDrag {
    source: MutNullableDom<Element>,
    #[no_trace]
    pressed_at: Cell<Point2D<f32, CSSPixel>>,
    is_active: Cell<bool>,
    target: MutNullableDom<Element>,
    #[ignore_malloc_size_of = "Small, and only there during a drag"]
    #[no_trace]
    store: RefCell<Option<DragDataStore>>,
    effect_allowed: RefCell<String>,
    /// What would happen if the user let go now.
    #[no_trace]
    operation: Cell<Operation>,
}

#[derive(Clone, Copy, Debug, Default, MallocSizeOf, PartialEq)]
enum Operation {
    #[default]
    None,
    Copy,
    Link,
    Move,
}

impl Operation {
    fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Copy => "copy",
            Self::Link => "link",
            Self::Move => "move",
        }
    }

    fn from_name(name: &str) -> Self {
        match name {
            "copy" => Self::Copy,
            "link" => Self::Link,
            "move" => Self::Move,
            _ => Self::None,
        }
    }

    /// What `dropEffect` is before a page has set it.
    fn proposed(effect_allowed: &str, source: &Element) -> Self {
        match effect_allowed {
            "none" => Self::None,
            "link" => Self::Link,
            "linkMove" | "move" => Self::Move,
            "uninitialized" if source.is::<HTMLAnchorElement>() => Self::Link,
            _ => Self::Copy,
        }
    }

    /// The effect that a page has chosen, if the source allows it.
    fn chosen(self, effect_allowed: &str) -> Self {
        let is_allowed = match (effect_allowed, self) {
            ("all" | "uninitialized", _) => true,
            (_, Self::None) => true,
            (_, Self::Copy) => matches!(effect_allowed, "copy" | "copyLink" | "copyMove"),
            (_, Self::Link) => matches!(effect_allowed, "link" | "copyLink" | "linkMove"),
            (_, Self::Move) => matches!(effect_allowed, "move" | "copyMove" | "linkMove"),
        };
        if is_allowed { self } else { Self::None }
    }

    fn cursor(self) -> Cursor {
        match self {
            Self::None => Cursor::NoDrop,
            Self::Copy => Cursor::Copy,
            Self::Link => Cursor::Alias,
            Self::Move => Cursor::Grabbing,
        }
    }
}

/// The element that would be dragged from here.
fn draggable_around(node: &Node) -> Option<DomRoot<Element>> {
    for ancestor in node.inclusive_ancestors(ShadowIncluding::Yes) {
        // Where text can be selected or typed, the mouse does that.
        if ancestor.is::<HTMLTextAreaElement>() ||
            ancestor.is::<HTMLSelectElement>() ||
            ancestor.is::<HTMLInputElement>() ||
            ancestor.is_editing_host()
        {
            return None;
        }
        if let Some(element) = DomRoot::downcast::<Element>(ancestor) &&
            element.is::<HTMLElement>() &&
            is_draggable(&element)
        {
            return Some(element);
        }
    }
    None
}

impl ElementDrag {
    /// The button was pressed on this node. Returns whether that may become a drag.
    pub(crate) fn press(&self, node: &Node, place: Point2D<f32, CSSPixel>) -> bool {
        let source = draggable_around(node);
        self.source.set(source.as_deref());
        self.pressed_at.set(place);
        source.is_some()
    }

    /// The button was released without a drag, or the page wants none.
    pub(crate) fn forget(&self) {
        self.source.set(None);
        self.target.set(None);
        self.is_active.set(false);
        self.operation.set(Operation::None);
        *self.store.borrow_mut() = None;
    }

    pub(crate) fn is_active(&self) -> bool {
        self.is_active.get()
    }

    /// Starts to drag if the mouse has gone far enough and the page doesn't mind.
    pub(crate) fn maybe_start(
        &self,
        cx: &mut JSContext,
        window: &Window,
        place: DragPlace,
        point: Point2D<f32, CSSPixel>,
    ) -> bool {
        let Some(source) = self.source.get() else {
            return false;
        };
        let pressed_at = self.pressed_at.get();
        if (point - pressed_at).length() < DRAG_DISTANCE {
            return false;
        }
        if !source.is_connected() {
            self.forget();
            return false;
        }

        let mut store = DragDataStore::new();
        let address = source
            .downcast::<HTMLAnchorElement>()
            .and_then(|link| link.full_href_url_for_user_interface())
            .map(|address| address.to_string())
            .or_else(|| {
                let image = source.downcast::<HTMLImageElement>()?;
                Some(image.full_image_url_for_user_interface()?.to_string())
            });
        if let Some(address) = address {
            let address = DOMString::from(address);
            store.set_data(DOMString::from_static("text/uri-list"), address.clone());
            store.set_data(DOMString::from_static("text/plain"), address);
        }
        *self.store.borrow_mut() = Some(store);
        *self.effect_allowed.borrow_mut() = "uninitialized".to_owned();
        self.is_active.set(true);

        // The event tells where the button was pressed, not where the mouse is by now.
        let moved = (point - pressed_at).to_i32();
        let place = DragPlace {
            screen: place.screen - moved,
            client: place.client - moved,
            page: place.page - moved,
            ..place
        };
        let (is_canceled, _) = self.fire(
            cx,
            window,
            "dragstart",
            &source,
            None,
            place,
            Mode::ReadWrite,
            Operation::None,
        );
        if is_canceled || !self.is_active.get() {
            self.forget();
            return false;
        }
        true
    }

    /// The mouse has moved, and is over `target` now. Returns the cursor that fits.
    pub(crate) fn move_to(
        &self,
        cx: &mut JSContext,
        window: &Window,
        target: Option<&Element>,
        place: DragPlace,
    ) -> Option<Cursor> {
        let source = self.source.get()?;
        self.fire(
            cx,
            window,
            "drag",
            &source,
            None,
            place,
            Mode::Protected,
            Operation::None,
        );

        let proposed = Operation::proposed(&self.effect_allowed.borrow(), &source);
        let before = self.target.get();
        if before.as_deref() != target {
            self.target.set(target);
            if let Some(target) = target {
                let from = before.as_deref();
                self.fire(
                    cx,
                    window,
                    "dragenter",
                    target,
                    from,
                    place,
                    Mode::Protected,
                    proposed,
                );
            }
            if let Some(before) = &before {
                self.fire(
                    cx,
                    window,
                    "dragleave",
                    before,
                    target,
                    place,
                    Mode::Protected,
                    Operation::None,
                );
            }
        }

        let mut operation = Operation::None;
        if let Some(target) = target {
            let (is_canceled, effect) = self.fire(
                cx,
                window,
                "dragover",
                target,
                None,
                place,
                Mode::Protected,
                proposed,
            );
            if is_canceled {
                operation = effect.chosen(&self.effect_allowed.borrow());
            }
        }
        self.operation.set(operation);
        Some(operation.cursor())
    }

    /// The user has let go, or has given up.
    pub(crate) fn end(
        &self,
        cx: &mut JSContext,
        window: &Window,
        place: DragPlace,
        is_dropped: bool,
    ) {
        let mut operation = self.operation.get();
        if let Some(target) = self.target.get() {
            if is_dropped && operation != Operation::None {
                let (is_canceled, effect) = self.fire(
                    cx,
                    window,
                    "drop",
                    &target,
                    None,
                    place,
                    Mode::ReadOnly,
                    operation,
                );
                operation = if is_canceled { effect } else { Operation::None };
            } else {
                self.fire(
                    cx,
                    window,
                    "dragleave",
                    &target,
                    None,
                    place,
                    Mode::Protected,
                    Operation::None,
                );
                operation = Operation::None;
            }
        }
        if let Some(source) = self.source.get().filter(|source| source.is_connected()) {
            self.fire(
                cx,
                window,
                "dragend",
                &source,
                None,
                place,
                Mode::Protected,
                operation,
            );
        }
        self.forget();
    }

    /// Returns whether the page has cancelled the event, and the effect that it has chosen.
    #[expect(clippy::too_many_arguments)]
    fn fire(
        &self,
        cx: &mut JSContext,
        window: &Window,
        name: &'static str,
        target: &Element,
        related_target: Option<&Element>,
        place: DragPlace,
        mode: Mode,
        effect: Operation,
    ) -> (bool, Operation) {
        let Some(mut store) = self.store.borrow_mut().take() else {
            return (false, Operation::None);
        };
        store.set_mode(mode);
        let effect_allowed = self.effect_allowed.borrow().clone();
        let transfer =
            DataTransfer::new_for_drag(cx, window, store, effect.name(), &effect_allowed);
        let event = DragEvent::new_for_platform(
            cx,
            window,
            Atom::from(name),
            !matches!(name, "dragleave" | "dragend"),
            place,
            related_target.map(|target| target.upcast()),
            &transfer,
        );
        event.upcast::<Event>().fire(cx, target.upcast());
        if mode == Mode::ReadWrite {
            *self.effect_allowed.borrow_mut() = transfer.EffectAllowed().to_string();
        }
        *self.store.borrow_mut() = transfer.take_store();
        let effect = Operation::from_name(&transfer.DropEffect().str());
        (event.upcast::<Event>().DefaultPrevented(), effect)
    }
}
