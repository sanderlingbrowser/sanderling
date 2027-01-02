/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */
use dom_struct::dom_struct;
use js::context::JSContext;
use js::conversions::ToJSValConvertible;
use js::gc::MutableHandleValue;
use js::jsapi::Heap;
use js::jsval::JSVal;
use js::rust::HandleValue;
use profile_traits::generic_callback::GenericCallback;
use script_bindings::cell::DomRefCell;
use script_bindings::codegen::GenericBindings::IDBIndexBinding::IDBIndexMethods;
use script_bindings::codegen::GenericBindings::IDBTransactionBinding::IDBTransactionMode;
use script_bindings::domstring::TracedDOMString;
use script_bindings::error::{Error, ErrorResult, Fallible};
use script_bindings::reflector::{Reflector, reflect_dom_object};
use script_bindings::str::DOMString;
use serde::{Deserialize, Serialize};
use storage_traits::indexeddb::{
    AsyncOperation, AsyncReadOnlyOperation, BackendResult, IndexedDBKeyRange, IndexedDBKeyType,
};

use crate::dom::bindings::codegen::Bindings::IDBCursorBinding::IDBCursorDirection;
use crate::dom::bindings::codegen::Bindings::IDBRecordBinding::IDBGetAllOptions;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::globalscope::GlobalScope;
use crate::dom::idbobjectstore::KeyPath;
use crate::dom::indexeddb::idbcursor::{IDBCursor, IterationParam, ObjectStoreOrIndex};
use crate::dom::indexeddb::idbcursorwithvalue::IDBCursorWithValue;
use crate::dom::indexeddb::idbobjectstore::IDBObjectStore;
use crate::dom::indexeddb::idbrequest::{IDBRequest, IdbResult};
use crate::dom::indexeddb::key::{
    WantedRecords, convert_value_to_key_range, extract_index_keys,
};

#[dom_struct]
pub(crate) struct IDBIndex {
    reflector_: Reflector,
    object_store: Dom<IDBObjectStore>,
    name: DomRefCell<TracedDOMString>,
    multi_entry: bool,
    unique: bool,
    key_path: KeyPath,
    #[ignore_malloc_size_of = "mozjs"]
    cached_key_path: Heap<JSVal>,
}

impl IDBIndex {
    pub fn new_inherited(
        object_store: &IDBObjectStore,
        name: DOMString,
        multi_entry: bool,
        unique: bool,
        key_path: KeyPath,
    ) -> IDBIndex {
        IDBIndex {
            reflector_: Reflector::new(),
            object_store: Dom::from_ref(object_store),
            name: DomRefCell::new(name.traced()),
            multi_entry,
            unique,
            key_path,
            cached_key_path: Heap::default(),
        }
    }

    pub fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        object_store: &IDBObjectStore,
        name: DOMString,
        multi_entry: bool,
        unique: bool,
        key_path: KeyPath,
    ) -> DomRoot<IDBIndex> {
        reflect_dom_object(
            cx,
            Box::new(IDBIndex::new_inherited(
                object_store,
                name,
                multi_entry,
                unique,
                key_path,
            )),
            global,
        )
    }

    pub(crate) fn object_store(&self) -> DomRoot<IDBObjectStore> {
        DomRoot::from_ref(&self.object_store)
    }

    /// The keys that this index has for a record with this value.
    pub(crate) fn extract_keys(
        &self,
        cx: &mut JSContext,
        value: HandleValue,
    ) -> Fallible<Vec<IndexedDBKeyType>> {
        extract_index_keys(cx, value, &self.key_path, self.multi_entry)
    }

    /// Sanderling: the steps that `get()`, `getAll()` and the like share.
    fn request<T, F>(
        &self,
        cx: &mut JSContext,
        query: HandleValue,
        null_disallowed: bool,
        operation: F,
    ) -> Fallible<DomRoot<IDBRequest>>
    where
        T: Into<IdbResult> + for<'a> Deserialize<'a> + Serialize + Send + Sync + 'static,
        F: FnOnce(
            GenericCallback<BackendResult<T>>,
            Option<String>,
            IndexedDBKeyRange,
        ) -> AsyncReadOnlyOperation,
    {
        // If index or index’s object store has been deleted, throw an "InvalidStateError"
        // DOMException.
        self.verify_not_deleted()?;

        // If transaction’s state is not active, then throw a "TransactionInactiveError"
        // DOMException.
        let transaction = self.object_store.transaction();
        if !transaction.is_active() || !transaction.is_usable() {
            return Err(Error::TransactionInactive(None));
        }

        // Let range be the result of converting a value to a key range with query. Rethrow any
        // exceptions.
        let range = convert_value_to_key_range(cx, query, Some(null_disallowed))?;

        let index = Some(self.Name().to_string());
        IDBRequest::execute_async(
            cx,
            &self.object_store,
            |callback| AsyncOperation::ReadOnly(operation(callback, index, range)),
            None,
            None,
        )
        .inspect(|request| request.set_index_source(self))
    }

    /// Added for Sanderling: the steps that `getAll()`, `getAllKeys()` and `getAllRecords()` share.
    /// <https://w3c.github.io/IndexedDB/#create-a-request-to-retrieve-multiple-items>
    fn request_many<T>(
        &self,
        cx: &mut JSContext,
        wanted: impl FnOnce(&mut JSContext) -> Fallible<WantedRecords>,
        operation: impl FnOnce(
            GenericCallback<BackendResult<T>>,
            Option<String>,
            WantedRecords,
        ) -> AsyncReadOnlyOperation,
    ) -> Fallible<DomRoot<IDBRequest>>
    where
        T: Into<IdbResult> + for<'a> Deserialize<'a> + Serialize + Send + Sync + 'static,
    {
        self.verify_not_deleted()?;
        let transaction = self.object_store.transaction();
        if !transaction.is_active() || !transaction.is_usable() {
            return Err(Error::TransactionInactive(None));
        }
        let wanted = wanted(cx)?;
        let index = Some(self.Name().to_string());
        IDBRequest::execute_async(
            cx,
            &self.object_store,
            |callback| AsyncOperation::ReadOnly(operation(callback, index, wanted)),
            None,
            None,
        )
        .inspect(|request| request.set_index_source(self))
    }

    pub(crate) fn verify_not_deleted(&self) -> ErrorResult {
        let stored_name = self.name.borrow().clone().root();
        let transaction = self.object_store.transaction();
        if !self.object_store.has_index(&stored_name) ||
            !transaction
                .get_db()
                .object_store_exists(&self.object_store.get_name())
        {
            return Err(Error::InvalidState(Some(
                "Index or its object store has been deleted".to_owned(),
            )));
        }
        Ok(())
    }

    /// <https://www.w3.org/TR/IndexedDB-3/#dom-idbindex-opencursor>
    /// <https://www.w3.org/TR/IndexedDB-3/#dom-idbindex-openkeycursor>
    fn open_cursor(
        &self,
        cx: &mut JSContext,
        query: HandleValue,
        direction: IDBCursorDirection,
        key_only: bool,
    ) -> Fallible<DomRoot<IDBRequest>> {
        // Step 1. Let transaction be this’s object store's transaction.
        let transaction = self.object_store.transaction();

        // Step 2. If index or its object store has been deleted, throw an "InvalidStateError" DOMException.
        self.verify_not_deleted()?;

        // Step 3. If transaction is not active, throw a "TransactionInactiveError" DOMException.
        if !transaction.is_active() || !transaction.is_usable() {
            return Err(Error::TransactionInactive(Some(
                "Transaction is not active".to_owned(),
            )));
        }

        // Step 4. Let range be the result of running the steps to convert a value to a key range with query.
        let range = convert_value_to_key_range(cx, query, Some(false))?;

        // Step 5. Let cursor be a new cursor with transaction, direction, source: Index, range.
        let cursor = if key_only {
            IDBCursor::new(
                cx,
                &self.global(),
                &transaction,
                direction,
                false,
                ObjectStoreOrIndex::Index(Dom::from_ref(self)),
                range.clone(),
                key_only,
            )
        } else {
            DomRoot::upcast(IDBCursorWithValue::new(
                cx,
                &self.global(),
                &transaction,
                direction,
                false,
                ObjectStoreOrIndex::Index(Dom::from_ref(self)),
                range.clone(),
                key_only,
            ))
        };

        // Step 6. Asynchronously execute a request with iteration_param.
        let iteration_param = IterationParam {
            cursor: Trusted::new(&cursor),
            key: None,
            primary_key: None,
            count: None,
        };

        IDBRequest::execute_async(
            cx,
            &self.object_store,
            |callback| cursor.iterate_operation(callback, &iteration_param),
            None,
            Some(iteration_param.clone()),
        )
        .inspect(|request| {
            request.set_index_source(self);
            cursor.set_request(request);
        })
    }
}

impl IDBIndexMethods<crate::DomTypeHolder> for IDBIndex {
    /// <https://www.w3.org/TR/IndexedDB/#dom-idbindex-name>
    fn Name(&self) -> DOMString {
        self.name.borrow().clone().root()
    }

    /// <https://www.w3.org/TR/IndexedDB/#ref-for-dom-idbindex-name%E2%91%A2>
    fn SetName(&self, name: DOMString) -> ErrorResult {
        // Step 1: Let name be the given value.
        // Step 2: Let transaction be this’s transaction.
        let transaction = self.object_store.transaction();

        // Step 3: Let index be this’s index.
        // We do not have an explicit object representing the underlying index.

        // Step 4: If transaction is not an upgrade transaction, throw an "InvalidStateError" DOMException.
        if transaction.get_mode() != IDBTransactionMode::Versionchange {
            return Err(Error::InvalidState(Some(
                "Transaction is not an upgrade transaction".to_owned(),
            )));
        }

        // Step 5: If transaction’s state is not active, then throw a "TransactionInactiveError" DOMException.
        if !transaction.is_active() {
            return Err(Error::TransactionInactive(Some(
                "Transaction is not active while updating index name".to_owned(),
            )));
        }

        // Step 6: If index or index’s object store has been deleted, throw an "InvalidStateError" DOMException.
        let mut stored_name = self.name.borrow_mut();
        if !self.object_store.has_index(&stored_name) ||
            !transaction
                .get_db()
                .object_store_exists(&self.object_store.get_name())
        {
            return Err(Error::InvalidState(Some(
                "Index or its object store has been deleted".to_owned(),
            )));
        }

        // Step 7: If index’s name is equal to name, terminate these steps.
        if *stored_name == *name {
            return Ok(());
        }

        // Step 8: If an index named name already exists in index’s object store, throw a "ConstraintError" DOMException.
        if self.object_store.has_index(&name) {
            return Err(Error::Constraint(Some(
                "An index with the given name already exists".to_owned(),
            )));
        }

        // Step 9: Set index’s name to name.
        self.object_store.rename_index(&stored_name, &name);

        // Step 10: Set this’s name to name.
        *stored_name = name.traced();
        Ok(())
    }

    /// <https://www.w3.org/TR/IndexedDB/#dom-idbindex-objectstore>
    fn ObjectStore(&self) -> DomRoot<IDBObjectStore> {
        self.object_store.as_rooted()
    }

    /// <https://www.w3.org/TR/IndexedDB/#dom-idbindex-multientry>
    fn MultiEntry(&self) -> bool {
        self.multi_entry
    }

    /// <https://www.w3.org/TR/IndexedDB/#dom-idbindex-unique>
    fn Unique(&self) -> bool {
        self.unique
    }

    /// <https://www.w3.org/TR/IndexedDB/#dom-idbindex-keypath>
    fn KeyPath(&self, cx: &mut JSContext, mut retval: MutableHandleValue) {
        if self.cached_key_path.get().is_undefined() {
            match &self.key_path {
                KeyPath::String(string) => string.to_jsval(cx, retval.reborrow()),
                KeyPath::StringSequence(sequence) => sequence.to_jsval(cx, retval.reborrow()),
            }
            self.cached_key_path.set(retval.get());
        } else {
            retval.set(self.cached_key_path.get());
        }
    }

    /// <https://www.w3.org/TR/IndexedDB-3/#dom-idbindex-get>
    fn Get(&self, cx: &mut JSContext, query: HandleValue) -> Fallible<DomRoot<IDBRequest>> {
        self.request(cx, query, true, |callback, index, key_range| {
            AsyncReadOnlyOperation::GetItem {
                callback,
                index,
                key_range,
            }
        })
    }

    /// <https://www.w3.org/TR/IndexedDB-3/#dom-idbindex-getkey>
    fn GetKey(&self, cx: &mut JSContext, query: HandleValue) -> Fallible<DomRoot<IDBRequest>> {
        self.request(cx, query, true, |callback, index, key_range| {
            AsyncReadOnlyOperation::GetKey {
                callback,
                index,
                key_range,
            }
        })
    }

    /// <https://w3c.github.io/IndexedDB/#dom-idbindex-getall>
    fn GetAll(
        &self,
        cx: &mut JSContext,
        query_or_options: HandleValue,
        count: Option<u32>,
    ) -> Fallible<DomRoot<IDBRequest>> {
        self.request_many(
            cx,
            |cx| WantedRecords::from_query_or_options(cx, query_or_options, count),
            |callback, index, wanted| AsyncReadOnlyOperation::GetAllItems {
                callback,
                index,
                key_range: wanted.range,
                count: wanted.count,
                direction: wanted.direction,
            },
        )
    }

    /// <https://w3c.github.io/IndexedDB/#dom-idbindex-getallkeys>
    fn GetAllKeys(
        &self,
        cx: &mut JSContext,
        query_or_options: HandleValue,
        count: Option<u32>,
    ) -> Fallible<DomRoot<IDBRequest>> {
        self.request_many(
            cx,
            |cx| WantedRecords::from_query_or_options(cx, query_or_options, count),
            |callback, index, wanted| AsyncReadOnlyOperation::GetAllKeys {
                callback,
                index,
                key_range: wanted.range,
                count: wanted.count,
                direction: wanted.direction,
            },
        )
    }

    /// <https://w3c.github.io/IndexedDB/#dom-idbindex-getallrecords>
    fn GetAllRecords(
        &self,
        cx: &mut JSContext,
        options: &IDBGetAllOptions,
    ) -> Fallible<DomRoot<IDBRequest>> {
        self.request_many(
            cx,
            |cx| WantedRecords::from_options(cx, options),
            |callback, index, wanted| AsyncReadOnlyOperation::GetAllRecords {
                callback,
                index,
                key_range: wanted.range,
                count: wanted.count,
                direction: wanted.direction,
            },
        )
    }

    /// <https://www.w3.org/TR/IndexedDB-3/#dom-idbindex-count>
    fn Count(&self, cx: &mut JSContext, query: HandleValue) -> Fallible<DomRoot<IDBRequest>> {
        self.request(cx, query, false, |callback, index, key_range| {
            AsyncReadOnlyOperation::Count {
                callback,
                index,
                key_range,
            }
        })
    }

    /// <https://www.w3.org/TR/IndexedDB-3/#dom-idbindex-opencursor>
    fn OpenCursor(
        &self,
        cx: &mut JSContext,
        query: HandleValue,
        direction: IDBCursorDirection,
    ) -> Fallible<DomRoot<IDBRequest>> {
        self.open_cursor(cx, query, direction, false)
    }

    /// <https://www.w3.org/TR/IndexedDB-3/#dom-idbindex-openkeycursor>
    fn OpenKeyCursor(
        &self,
        cx: &mut JSContext,
        query: HandleValue,
        direction: IDBCursorDirection,
    ) -> Fallible<DomRoot<IDBRequest>> {
        self.open_cursor(cx, query, direction, true)
    }
}
