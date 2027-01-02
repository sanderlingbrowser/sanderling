/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::JSContext;
use js::jsapi::Heap;
use js::jsval::{JSVal, UndefinedValue};
use js::rust::{HandleValue, MutableHandleValue};
use script_bindings::reflector::{Reflector, reflect_dom_object};
use storage_traits::indexeddb::IndexedDBRecord;

use crate::dom::bindings::codegen::Bindings::IDBRecordBinding::IDBRecordMethods;
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::structuredclone;
use crate::dom::globalscope::GlobalScope;
use crate::dom::indexeddb::key::key_type_to_jsval;

/// Added for Sanderling: <https://w3c.github.io/IndexedDB/#record-interface>
#[dom_struct]
pub(crate) struct IDBRecord {
    reflector_: Reflector,
    #[ignore_malloc_size_of = "mozjs"]
    key: Heap<JSVal>,
    #[ignore_malloc_size_of = "mozjs"]
    primary_key: Heap<JSVal>,
    #[ignore_malloc_size_of = "mozjs"]
    value: Heap<JSVal>,
}

impl IDBRecord {
    pub(crate) fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        record: IndexedDBRecord,
    ) -> Fallible<DomRoot<Self>> {
        rooted!(&in(cx) let mut key = UndefinedValue());
        rooted!(&in(cx) let mut primary_key = UndefinedValue());
        rooted!(&in(cx) let mut value = UndefinedValue());
        key_type_to_jsval(cx, &record.key, key.handle_mut());
        key_type_to_jsval(cx, &record.primary_key, primary_key.handle_mut());
        let data = structuredclone::from_stored(&record.value)?;
        structuredclone::read(cx, global, data, value.handle_mut())?;

        let object = reflect_dom_object(
            cx,
            Box::new(Self {
                reflector_: Reflector::new(),
                key: Default::default(),
                primary_key: Default::default(),
                value: Default::default(),
            }),
            global,
        );
        let set = |place: &Heap<JSVal>, value: HandleValue| place.set(value.get());
        set(&object.key, key.handle());
        set(&object.primary_key, primary_key.handle());
        set(&object.value, value.handle());
        Ok(object)
    }
}

impl IDBRecordMethods<crate::DomTypeHolder> for IDBRecord {
    /// <https://w3c.github.io/IndexedDB/#dom-idbrecord-key>
    fn Key(&self, _: &mut JSContext, mut result: MutableHandleValue) {
        result.set(self.key.get());
    }

    /// <https://w3c.github.io/IndexedDB/#dom-idbrecord-primarykey>
    fn PrimaryKey(&self, _: &mut JSContext, mut result: MutableHandleValue) {
        result.set(self.primary_key.get());
    }

    /// <https://w3c.github.io/IndexedDB/#dom-idbrecord-value>
    fn Value(&self, _: &mut JSContext, mut result: MutableHandleValue) {
        result.set(self.value.get());
    }
}
