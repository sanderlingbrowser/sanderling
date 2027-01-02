/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */
use std::ops::{Deref, DerefMut};
use std::path::PathBuf;
use std::str::FromStr;

use malloc_size_of_derive::MallocSizeOf;
use net_traits::sites::Sites;
use serde::{Deserialize, Serialize};
use servo_base::generic_channel::{
    self, GenericCallback, GenericReceiver, GenericSender, SendResult,
};
use servo_base::id::WebViewId;
use servo_url::ImmutableOrigin;

#[derive(Clone, Debug, Deserialize, MallocSizeOf, Serialize)]
pub struct ClientStorageThreadHandle {
    sender: GenericSender<ClientStorageThreadMessage>,
}

impl ClientStorageThreadHandle {
    pub fn new(sender: GenericSender<ClientStorageThreadMessage>) -> Self {
        ClientStorageThreadHandle { sender }
    }

    /// Sanderling: while the browser closes, the storage thread may have ended already. The message
    /// is dropped then, and with it its `sender`, so that whoever waits for an answer gets an error.
    fn send_or_drop(&self, message: ClientStorageThreadMessage) {
        let _ = self.sender.send(message);
    }

    pub fn obtain_a_storage_bottle_map(
        &self,
        storage_type: StorageType,
        webview: Option<WebViewId>,
        storage_identifier: StorageIdentifier,
        origin: ImmutableOrigin,
    ) -> GenericReceiver<Result<StorageProxyMap, String>> {
        let (sender, receiver) = generic_channel::channel().unwrap();
        let message = ClientStorageThreadMessage::ObtainBottleMap {
            storage_type,
            webview,
            storage_identifier,
            origin,
            sender,
        };
        self.send_or_drop(message);
        receiver
    }

    pub fn create_database(
        &self,
        bottle_id: i64,
        name: String,
    ) -> GenericReceiver<Result<(PathBuf, bool), String>> {
        let (sender, receiver) = generic_channel::channel().unwrap();
        let message = ClientStorageThreadMessage::CreateDatabase {
            bottle_id,
            name,
            sender,
        };
        self.send_or_drop(message);
        receiver
    }

    pub fn delete_database(
        &self,
        bottle_id: i64,
        name: String,
    ) -> GenericReceiver<Result<(), String>> {
        let (sender, receiver) = generic_channel::channel().unwrap();
        let message = ClientStorageThreadMessage::DeleteDatabase {
            bottle_id,
            name,
            sender,
        };
        self.send_or_drop(message);
        receiver
    }

    /// Sanderling: see [`ClientStorageThreadMessage::FindDatabase`].
    pub fn find_database(&self, bottle_id: i64, name: String) -> GenericReceiver<Option<PathBuf>> {
        let (sender, receiver) = generic_channel::channel().unwrap();
        self.send_or_drop(ClientStorageThreadMessage::FindDatabase {
            bottle_id,
            name,
            sender,
        });
        receiver
    }

    /// Sanderling: see [`ClientStorageThreadMessage::ForgetCaches`].
    pub fn forget_caches(&self, sites: Sites) -> GenericReceiver<bool> {
        let (sender, receiver) = generic_channel::channel().unwrap();
        self.send_or_drop(ClientStorageThreadMessage::ForgetCaches(sender, sites));
        receiver
    }

    pub fn persisted(
        &self,
        origin: ImmutableOrigin,
        sender: GenericCallback<Result<bool, String>>,
    ) -> SendResult {
        self.sender
            .send(ClientStorageThreadMessage::Persisted { origin, sender })
    }

    pub fn persist(
        &self,
        origin: ImmutableOrigin,
        permission_granted: bool,
        sender: GenericCallback<Result<bool, String>>,
    ) -> SendResult {
        self.sender.send(ClientStorageThreadMessage::Persist {
            origin,
            permission_granted,
            sender,
        })
    }

    pub fn estimate(
        &self,
        origin: ImmutableOrigin,
        sender: GenericCallback<Result<(u64, u64), String>>,
    ) -> SendResult {
        self.sender
            .send(ClientStorageThreadMessage::Estimate { origin, sender })
    }
}

impl From<ClientStorageThreadHandle> for GenericSender<ClientStorageThreadMessage> {
    fn from(handle: ClientStorageThreadHandle) -> Self {
        handle.sender
    }
}

impl From<GenericSender<ClientStorageThreadMessage>> for ClientStorageThreadHandle {
    fn from(sender: GenericSender<ClientStorageThreadMessage>) -> Self {
        ClientStorageThreadHandle::new(sender)
    }
}

impl Deref for ClientStorageThreadHandle {
    type Target = GenericSender<ClientStorageThreadMessage>;

    fn deref(&self) -> &Self::Target {
        &self.sender
    }
}

impl DerefMut for ClientStorageThreadHandle {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.sender
    }
}

/// <https://storage.spec.whatwg.org/#storage-type>
#[derive(Debug, Deserialize, Serialize)]
pub enum StorageType {
    Local,
    Session,
}

impl StorageType {
    pub fn as_str(&self) -> &str {
        match self {
            StorageType::Local => "local",
            StorageType::Session => "session",
        }
    }
}

/// <https://storage.spec.whatwg.org/#bucket-mode>
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub enum Mode {
    /// It is initially "best-effort".
    #[default]
    BestEffort,
    Persistent,
}

impl Mode {
    pub fn as_str(&self) -> &str {
        match self {
            Mode::BestEffort => "best-effort",
            Mode::Persistent => "persistent",
        }
    }
}

impl FromStr for Mode {
    type Err = ();

    /// <https://storage.spec.whatwg.org/#bucket-mode>
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "best-effort" => Ok(Mode::BestEffort),
            "persistent" => Ok(Mode::Persistent),
            _ => Err(()),
        }
    }
}

/// <https://storage.spec.whatwg.org/#storage-identifier>
#[derive(Debug, Deserialize, Serialize)]
pub enum StorageIdentifier {
    Caches,
    IndexedDB,
    LocalStorage,
    ServiceWorkerRegistrations,
    SessionStorage,
}

impl StorageIdentifier {
    pub fn as_str(&self) -> &str {
        match self {
            StorageIdentifier::Caches => "caches",
            StorageIdentifier::IndexedDB => "indexeddb",
            StorageIdentifier::LocalStorage => "localstorage",
            StorageIdentifier::ServiceWorkerRegistrations => "serviceworkerregistration",
            StorageIdentifier::SessionStorage => "sessionstorage",
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub enum CreateBucketError<T> {
    BucketAlreadyExists,
    Internal(T),
}

impl<T> From<T> for CreateBucketError<T> {
    fn from(err: T) -> Self {
        CreateBucketError::Internal(err)
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub enum ClientStorageErrorr<T> {
    BottleAlreadyExists,
    BucketDoesNotExist,
    DatabaseAlreadyExists,
    DatabaseDoesNotExist,
    DirectoryCreationFailed,
    DirectoryDeletionFailed,
    SessionStorageRequiresWindow,
    Internal(T),
}

impl<T> From<T> for ClientStorageErrorr<T> {
    fn from(err: T) -> Self {
        ClientStorageErrorr::Internal(err)
    }
}

/// <https://storage.spec.whatwg.org/#storage-proxy-map>
#[derive(Clone, Debug, Deserialize, MallocSizeOf, Serialize)]
pub struct StorageProxyMap {
    pub bottle_id: i64,
    pub handle: ClientStorageThreadHandle,
}

#[derive(Debug, Deserialize, Serialize)]
pub enum ClientStorageThreadMessage {
    ObtainBottleMap {
        storage_type: StorageType,
        webview: Option<WebViewId>,
        storage_identifier: StorageIdentifier,
        origin: ImmutableOrigin,
        sender: GenericSender<Result<StorageProxyMap, String>>,
    },
    CreateDatabase {
        bottle_id: i64,
        name: String,
        /// Boolean stands for "created".
        sender: GenericSender<Result<(PathBuf, bool), String>>,
    },
    DeleteDatabase {
        bottle_id: i64,
        name: String,
        sender: GenericSender<Result<(), String>>,
    },
    /// Sanderling: the folder of a database, if there is one, without making it.
    FindDatabase {
        bottle_id: i64,
        name: String,
        sender: GenericSender<Option<PathBuf>>,
    },
    /// Sanderling: deletes the caches of these sites, which nobody may have open. Only the thread
    /// of the caches uses this. Answers whether that worked.
    ForgetCaches(GenericSender<bool>, Sites),
    Persisted {
        origin: ImmutableOrigin,
        sender: GenericCallback<Result<bool, String>>,
    },
    Persist {
        origin: ImmutableOrigin,
        permission_granted: bool,
        sender: GenericCallback<Result<bool, String>>,
    },
    Estimate {
        origin: ImmutableOrigin,
        sender: GenericCallback<Result<(u64, u64), String>>,
    },
    /// Sanderling: the origins that have databases, and how many bytes those take.
    ListOrigins(GenericSender<Vec<(String, u64)>>),
    /// Sanderling: deletes the databases of these sites, which nobody may have open, but not their
    /// caches, see `ForgetCaches`. Answers whether that worked.
    Forget(GenericSender<bool>, Sites),
    Exit(GenericSender<()>),
}
