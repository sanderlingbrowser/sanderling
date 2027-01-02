/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! This module contains implementations of structured data as described in
//! <https://html.spec.whatwg.org/multipage/#safe-passing-of-structured-data>

mod serializable;
mod transferable;

use std::any::Any;
use std::fmt;
use std::sync::Arc;

use log::warn;
use malloc_size_of_derive::MallocSizeOf;
use rustc_hash::{FxBuildHasher, FxHashMap};
use serde::{Deserialize, Serialize};
pub use serializable::*;
use servo_base::id::{
    BlobId, CryptoKeyId, DomExceptionId, DomMatrixId, DomPointId, DomQuadId, DomRectId, FileId,
    FileListId, ImageBitmapId, ImageDataId, MessagePortId, OffscreenCanvasId, PipelineId,
    QuotaExceededErrorId,
};
use strum::IntoEnumIterator;
pub use transferable::*;

/// A data-holder for serialized data and transferred objects.
/// <https://html.spec.whatwg.org/multipage/#structuredserializewithtransfer>
///
/// Sanderling: databases on disk keep this as it is. Whoever changes a field, here or in what is
/// inside, has to let `structuredclone::from_stored` in servo-script read the earlier form.
#[derive(Debug, Default, Deserialize, MallocSizeOf, Serialize)]
pub struct StructuredSerializedData {
    /// Data serialized by SpiderMonkey.
    pub serialized: Vec<u8>,
    /// Serialized in a structured callback,
    pub blobs: Option<FxHashMap<BlobId, BlobImpl>>,
    /// Serialized files.
    pub files: Option<FxHashMap<FileId, SerializableFile>>,
    /// Serialized file lists.
    pub file_lists: Option<FxHashMap<FileListId, SerializableFileList>>,
    /// Serialized point objects.
    pub points: Option<FxHashMap<DomPointId, DomPoint>>,
    /// Serialized rect objects.
    pub rects: Option<FxHashMap<DomRectId, DomRect>>,
    /// Serialized quad objects.
    pub quads: Option<FxHashMap<DomQuadId, DomQuad>>,
    /// Serialized matrix objects.
    pub matrices: Option<FxHashMap<DomMatrixId, DomMatrix>>,
    /// Serialized exception objects.
    pub exceptions: Option<FxHashMap<DomExceptionId, DomException>>,
    /// Serialized quota exceeded errors.
    pub quota_exceeded_errors:
        Option<FxHashMap<QuotaExceededErrorId, SerializableQuotaExceededError>>,
    /// Transferred objects.
    pub ports: Option<FxHashMap<MessagePortId, MessagePortImpl>>,
    /// Transform streams transferred objects.
    pub transform_streams: Option<FxHashMap<MessagePortId, TransformStreamData>>,
    /// Serialized image bitmap objects.
    pub image_bitmaps: Option<FxHashMap<ImageBitmapId, SerializableImageBitmap>>,
    /// Transferred image bitmap objects.
    pub transferred_image_bitmaps: Option<FxHashMap<ImageBitmapId, SerializableImageBitmap>>,
    /// Transferred offscreen canvas objects.
    pub offscreen_canvases: Option<FxHashMap<OffscreenCanvasId, TransferableOffscreenCanvas>>,
    /// Serialized image data objects.
    pub image_data: Option<FxHashMap<ImageDataId, SerializableImageData>>,
    /// Serialized crypto key objects.
    pub crypto_keys: Option<FxHashMap<CryptoKeyId, SerializableCryptoKey>>,
    /// Sanderling: shared memory. It never leaves the process: who reads the data in another one
    /// finds nothing here, and an error in its place.
    #[serde(skip)]
    #[ignore_malloc_size_of = "Counted by the script engine"]
    pub shared: SharedWithClone,
    /// Sanderling: where `shared` waits if the data goes through the constellation, as with
    /// message ports. Only the process that wrote it can find it.
    pub shared_left: Option<SharedLeft>,
}

/// Sanderling: see [`StructuredSerializedData::shared_left`].
#[derive(Clone, Copy, Debug, Deserialize, Eq, MallocSizeOf, PartialEq, Serialize)]
pub struct SharedLeft {
    /// The page that has written it.
    pub page: PipelineId,
    pub number: u64,
}

/// Sanderling: what the script engine shares with a clone.
#[derive(Clone, Default)]
pub struct SharedWithClone(Option<Arc<dyn Any + Send + Sync>>);

impl SharedWithClone {
    pub fn new<T: Any + Send + Sync>(shared: Option<T>) -> Self {
        Self(shared.map(|shared| Arc::new(shared) as _))
    }

    pub fn get<T: Any>(&self) -> Option<&T> {
        self.0.as_ref()?.downcast_ref()
    }
}

impl fmt::Debug for SharedWithClone {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        write!(formatter, "SharedWithClone({})", self.0.is_some())
    }
}

impl StructuredSerializedData {
    /// Sanderling: the names of all ports that whoever reads this gets, also of those in messages
    /// that wait in another port.
    pub fn names_of_ports(&self) -> Vec<MessagePortId> {
        let mut names = Vec::new();
        let mut unread = vec![self];
        while let Some(data) = unread.pop() {
            let streams = data.transform_streams.iter().flatten();
            let ends = streams.flat_map(|(_, stream)| [&stream.readable, &stream.writable]);
            let ports = data.ports.iter().flatten();
            for (name, port) in ports.chain(ends.map(|(name, port)| (name, port))) {
                names.extend([*name, *port.message_port_id()]);
                unread.extend(port.waiting_messages().map(|task| &task.data));
            }
        }
        names
    }

    fn is_empty(&self, val: Transferrable) -> bool {
        fn is_field_empty<K, V>(field: &Option<FxHashMap<K, V>>) -> bool {
            field.as_ref().is_none_or(|h| h.is_empty())
        }
        match val {
            Transferrable::ImageBitmap => is_field_empty(&self.transferred_image_bitmaps),
            Transferrable::MessagePort => is_field_empty(&self.ports),
            Transferrable::OffscreenCanvas => is_field_empty(&self.offscreen_canvases),
            Transferrable::ReadableStream => is_field_empty(&self.ports),
            Transferrable::WritableStream => is_field_empty(&self.ports),
            Transferrable::TransformStream => is_field_empty(&self.ports),
        }
    }

    /// Clone all values of the same type stored in this StructuredSerializedData
    /// into another instance.
    fn clone_all_of_type<T: BroadcastClone>(&self, cloned: &mut StructuredSerializedData) {
        let existing = T::source(self);
        let Some(existing) = existing else { return };
        let mut clones = FxHashMap::with_capacity_and_hasher(existing.len(), FxBuildHasher);

        for (original_id, obj) in existing.iter() {
            if let Some(clone) = obj.clone_for_broadcast() {
                clones.insert(*original_id, clone);
            }
        }

        *T::destination(cloned) = Some(clones);
    }

    /// Clone the serialized data for use with broadcast-channels.
    pub fn clone_for_broadcast(&self) -> StructuredSerializedData {
        for transferrable in Transferrable::iter() {
            if !self.is_empty(transferrable) {
                // Not panicking only because this is called from the constellation.
                warn!(
                    "Attempt to broadcast structured serialized data including {:?} (should never happen).",
                    transferrable,
                );
            }
        }

        let serialized = self.serialized.clone();

        let mut cloned = StructuredSerializedData {
            serialized,
            ..Default::default()
        };

        for serializable in Serializable::iter() {
            let clone_impl = serializable.clone_values();
            clone_impl(self, &mut cloned);
        }

        cloned
    }
}
