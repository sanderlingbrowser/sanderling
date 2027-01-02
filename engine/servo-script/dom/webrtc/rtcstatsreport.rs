/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use js::jsapi::{Heap, JSObject};
use js::jsval::UndefinedValue;
use js::rust::wrappers2::{JS_ClearPendingException, JS_GetElement, JS_ParseJSON};
use script_bindings::cell::DomRefCell;
use script_bindings::like::Maplike;
use script_bindings::reflector::{Reflector, reflect_dom_object};

use crate::dom::bindings::codegen::Bindings::RTCStatsReportBinding::RTCStatsReportMethods;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::window::Window;

#[dom_struct]
pub(crate) struct RTCStatsReport {
    reflector_: Reflector,
    #[ignore_malloc_size_of = "mozjs"]
    entries: DomRefCell<Vec<Entry>>,
}

#[derive(JSTraceable)]
struct Entry {
    id: String,
    object: Box<Heap<*mut JSObject>>,
}

impl RTCStatsReport {
    /// Each of the objects has an `id`.
    #[expect(unsafe_code)]
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        objects: Vec<serde_json::Value>,
    ) -> DomRoot<RTCStatsReport> {
        let report = Box::new(RTCStatsReport {
            reflector_: Reflector::new(),
            entries: Default::default(),
        });
        let report = reflect_dom_object(cx, report, window);
        let ids: Vec<_> = objects
            .iter()
            .map(|object| object["id"].as_str().unwrap_or_default().to_owned())
            .collect();
        let text: Vec<u16> =
            serde_json::Value::Array(objects).to_string().encode_utf16().collect();
        rooted!(&in(cx) let mut array = UndefinedValue());
        // SAFETY: the text lives on, and its length is right.
        let is_read = unsafe {
            JS_ParseJSON(cx, text.as_ptr(), text.len() as u32, array.handle_mut())
        };
        if !is_read || !array.is_object() {
            // SAFETY: the context is ours.
            unsafe { JS_ClearPendingException(cx) };
            return report;
        }
        rooted!(&in(cx) let array = array.to_object());
        for (index, id) in ids.into_iter().enumerate() {
            rooted!(&in(cx) let mut element = UndefinedValue());
            // SAFETY: both are rooted.
            let found = unsafe {
                JS_GetElement(cx, array.handle(), index as u32, element.handle_mut())
            };
            if found && element.is_object() {
                let object = Heap::boxed(element.to_object());
                report.entries.borrow_mut().push(Entry { id, object });
            }
        }
        report
    }
}

/// Objects are not rooted here: the bindings make a value of them at once, and until then the
/// report has them.
impl Maplike for RTCStatsReport {
    type Key = DOMString;
    type Value = *mut JSObject;

    fn get_index(&self, _: &mut JSContext, index: u32) -> Option<(DOMString, *mut JSObject)> {
        let entries = self.entries.borrow();
        let entry = entries.get(index as usize)?;
        Some((entry.id.as_str().into(), entry.object.get()))
    }

    fn get(&self, _: &mut JSContext, key: DOMString) -> Option<*mut JSObject> {
        let entries = self.entries.borrow();
        Some(entries.iter().find(|entry| key == *entry.id)?.object.get())
    }

    fn size(&self, _: &mut JSContext) -> u32 {
        self.entries.borrow().len() as u32
    }

    fn has(&self, _: &mut JSContext, key: DOMString) -> bool {
        self.entries.borrow().iter().any(|entry| key == *entry.id)
    }

    // Pages cannot change it.
    fn set(&self, _: &mut JSContext, _: DOMString, _: *mut JSObject) {}

    fn clear(&self, _: &mut JSContext) {}

    fn delete(&self, _: &mut JSContext, _: DOMString) -> bool {
        false
    }
}

impl RTCStatsReportMethods<crate::DomTypeHolder> for RTCStatsReport {
    fn Size(&self) -> u32 {
        self.entries.borrow().len() as u32
    }
}
