/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use dom_struct::dom_struct;
use js::context::{JSContext, NoGC};
use profile_traits::generic_channel;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use servo_base::generic_channel::{GenericSend, SendResult};
use servo_base::id::WebViewId;
use servo_constellation_traits::ScriptToConstellationMessage;
use servo_url::{ImmutableOrigin, ServoUrl};
use storage_traits::webstorage_thread::{WebStorageThreadMsg, WebStorageType};

use crate::dom::bindings::codegen::Bindings::StorageBinding::StorageMethods;
use crate::dom::bindings::error::{Error, ErrorResult};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::event::{Event, EventBubbles, EventCancelable};
use crate::dom::storageevent::StorageEvent;
use crate::dom::window::Window;
use crate::event_loop::known_storage::{self, Area};

/// Sanderling: maximum origin storage size (bytes) to snapshot in a single `GetAll` IPC.
const GET_ALL_MAX_BYTES: usize = 512 * 1024;

#[dom_struct]
pub(crate) struct Storage {
    reflector_: Reflector,
    #[no_trace]
    storage_type: WebStorageType,
}

impl Storage {
    fn new_inherited(storage_type: WebStorageType) -> Storage {
        Storage {
            reflector_: Reflector::new(),
            storage_type,
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        global: &Window,
        storage_type: WebStorageType,
    ) -> DomRoot<Storage> {
        reflect_dom_object(cx, Box::new(Storage::new_inherited(storage_type)), global)
    }

    fn webview_id(&self) -> WebViewId {
        self.global().as_window().window_proxy().webview_id()
    }

    fn get_url(&self) -> ServoUrl {
        self.global().get_url()
    }

    fn get_immutable_origin(&self) -> ImmutableOrigin {
        self.global().origin().immutable().clone()
    }

    /// Sanderling: see [`known_storage`].
    fn area(&self) -> Area {
        Area {
            storage_type: self.storage_type,
            webview_id: self.webview_id(),
            origin: self.get_immutable_origin(),
        }
    }

    /// Sanderling: populate `known_storage` with a full origin snapshot in a single IPC if this
    /// area is not yet snapshotted and has not exceeded `GET_ALL_MAX_BYTES`.
    fn try_snapshot_all(&self, area: &Area) -> bool {
        if !known_storage::should_snapshot(area) {
            return false;
        }

        let (sender, receiver) =
            generic_channel::channel(self.global().time_profiler_chan().clone()).unwrap();
        self.send_storage_msg(WebStorageThreadMsg::GetAll(
            sender,
            self.storage_type,
            self.webview_id(),
            self.get_immutable_origin(),
            GET_ALL_MAX_BYTES,
        ))
        .unwrap();
        match receiver.recv().unwrap() {
            Some(entries) => {
                known_storage::keep_all(area, entries);
                true
            },
            None => {
                known_storage::note_too_large(area);
                false
            },
        }
    }

    /// Sanderling: the names of all items, sorted. The number of items and single names come from
    /// this too, as scripts mostly go through all of them.
    fn with_names<R>(&self, get: impl Fn(&[String]) -> R) -> R {
        let area = self.area();
        if let Some(result) = known_storage::names(&area, &get) {
            return result;
        }

        if self.try_snapshot_all(&area) &&
            let Some(result) = known_storage::names(&area, &get)
        {
            return result;
        }

        let (sender, receiver) =
            generic_channel::channel(self.global().time_profiler_chan().clone()).unwrap();
        self.send_storage_msg(WebStorageThreadMsg::Keys(
            sender,
            self.storage_type,
            self.webview_id(),
            self.get_immutable_origin(),
        ))
        .unwrap();
        let names = receiver.recv().unwrap();
        let result = get(&names);
        known_storage::keep_names(&area, names);
        result
    }

    fn send_storage_msg(&self, msg: WebStorageThreadMsg) -> SendResult {
        GenericSend::send(self.global().storage_threads(), msg)
    }
}

impl StorageMethods<crate::DomTypeHolder> for Storage {
    /// <https://html.spec.whatwg.org/multipage/#dom-storage-length>
    fn Length(&self) -> u32 {
        self.with_names(|names| names.len() as u32)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-storage-key>
    fn Key(&self, index: u32) -> Option<DOMString> {
        self.with_names(|names| names.get(index as usize).cloned())
            .map(DOMString::from)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-storage-getitem>
    fn GetItem(&self, name: DOMString) -> Option<DOMString> {
        let name = String::from(name);
        let area = self.area();
        if let Some(value) = known_storage::item(&area, &name) {
            return value.map(DOMString::from);
        }

        if self.try_snapshot_all(&area) &&
            let Some(value) = known_storage::item(&area, &name)
        {
            return value.map(DOMString::from);
        }

        let (sender, receiver) =
            generic_channel::channel(self.global().time_profiler_chan().clone()).unwrap();
        let msg = WebStorageThreadMsg::GetItem(
            sender,
            self.storage_type,
            self.webview_id(),
            self.get_immutable_origin(),
            name.clone(),
        );
        self.send_storage_msg(msg).unwrap();
        let value = receiver.recv().unwrap();
        known_storage::keep_item(&area, name, value.clone());
        value.map(DOMString::from)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-storage-setitem>
    fn SetItem(&self, name: DOMString, value: DOMString) -> ErrorResult {
        let name = String::from(name);
        let value = String::from(value);
        let area = self.area();
        if known_storage::has(&area, &name, &value) {
            return Ok(());
        }

        let (sender, receiver) =
            generic_channel::channel(self.global().time_profiler_chan().clone()).unwrap();

        let msg = WebStorageThreadMsg::SetItem(
            sender,
            self.storage_type,
            self.webview_id(),
            self.get_immutable_origin(),
            name.clone(),
            value.clone(),
        );
        self.send_storage_msg(msg).unwrap();
        match receiver.recv().unwrap() {
            Err(_) => Err(Error::QuotaExceeded {
                quota: None,
                requested: None,
            }),
            Ok((changed, old_value)) => {
                known_storage::note_change(&area, name.clone(), Some(value.clone()));
                if changed {
                    self.broadcast_change_notification(Some(name), old_value, Some(value));
                }
                Ok(())
            },
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-storage-removeitem>
    fn RemoveItem(&self, name: DOMString) {
        let name = String::from(name);
        let area = self.area();
        // Sanderling: if `known_storage` already knows `name` is absent (directly or via a
        // complete snapshot / cached key list), skip the synchronous IPC — per spec, removing a
        // non-existent key does nothing and broadcasts no `storage` event.
        if matches!(known_storage::item(&area, &name), Some(None)) {
            return;
        }

        let (sender, receiver) =
            generic_channel::channel(self.global().time_profiler_chan().clone()).unwrap();

        let msg = WebStorageThreadMsg::RemoveItem(
            sender,
            self.storage_type,
            self.webview_id(),
            self.get_immutable_origin(),
            name.clone(),
        );
        self.send_storage_msg(msg).unwrap();
        let old_value = receiver.recv().unwrap();
        known_storage::note_change(&area, name.clone(), None);
        if let Some(old_value) = old_value {
            self.broadcast_change_notification(Some(name), Some(old_value), None);
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-storage-clear>
    fn Clear(&self) {
        let area = self.area();
        // Sanderling: skip the synchronous storage IPC when `known_storage` already knows this
        // storage area is empty (nothing changes and no `storage` event would be broadcast).
        if known_storage::is_empty(&area) {
            return;
        }

        let (sender, receiver) =
            generic_channel::channel(self.global().time_profiler_chan().clone()).unwrap();

        self.send_storage_msg(WebStorageThreadMsg::Clear(
            sender,
            self.storage_type,
            self.webview_id(),
            self.get_immutable_origin(),
        ))
        .unwrap();
        let has_changed = receiver.recv().unwrap();
        known_storage::note_clear(&area);
        if has_changed {
            self.broadcast_change_notification(None, None, None);
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#the-storage-interface:supported-property-names>
    fn SupportedPropertyNames(&self, _: &NoGC) -> Vec<DOMString> {
        self.with_names(|names| names.iter().cloned().map(DOMString::from).collect())
    }

    // check-tidy: no specs after this line
    fn NamedGetter(&self, name: DOMString) -> Option<DOMString> {
        self.GetItem(name)
    }

    fn NamedSetter(&self, name: DOMString, value: DOMString) -> ErrorResult {
        self.SetItem(name, value)
    }

    fn NamedDeleter(&self, name: DOMString) {
        self.RemoveItem(name);
    }
}

impl Storage {
    /// <https://html.spec.whatwg.org/multipage/#send-a-storage-notification>
    fn broadcast_change_notification(
        &self,
        key: Option<String>,
        old_value: Option<String>,
        new_value: Option<String>,
    ) {
        let storage = self.storage_type;
        let url = self.get_url();
        let msg = ScriptToConstellationMessage::BroadcastStorageEvent(
            storage, url, key, old_value, new_value,
        );
        self.global()
            .script_to_constellation_chan()
            .send(msg)
            .unwrap();
    }

    /// <https://html.spec.whatwg.org/multipage/#send-a-storage-notification>
    pub(crate) fn queue_storage_event(
        &self,
        url: ServoUrl,
        key: Option<String>,
        old_value: Option<String>,
        new_value: Option<String>,
    ) {
        let global = self.global();
        let this = Trusted::new(self);
        global.task_manager().dom_manipulation_task_source().queue(
            task!(send_storage_notification: move |cx| {
                let this = this.root();
                let global = this.global();
                let event = StorageEvent::new(
                    cx,
                    global.as_window(),
                    atom!("storage"),
                    EventBubbles::DoesNotBubble,
                    EventCancelable::NotCancelable,
                    key.map(DOMString::from),
                    old_value.map(DOMString::from),
                    new_value.map(DOMString::from),
                    DOMString::from(url.into_string()),
                    Some(&this),
                );
                event.upcast::<Event>().fire(cx, global.upcast());
            }),
        );
    }
}
