/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::fs::File;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::ops::Index;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{self, AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use embedder_traits::{
    EmbedderControlId, EmbedderControlResponse, FilePickerRequest, GenericEmbedderProxy,
    SelectedFile,
};
use headers::{ContentLength, ContentRange, HeaderMap, HeaderMapExt, Range};
use http::HeaderValue;
use http::header::CONTENT_TYPE;
use log::warn;
use mime::Mime;
use net_traits::blob_url_store::{BlobBuf, BlobTokenCommunicator, BlobURLStoreError};
use net_traits::filemanager_thread::{
    FileManagerResult, FileManagerThreadError, FileManagerThreadMsg, FileTokenCheck,
    GetTokenForFileReply, ReadFileProgress, RelativePos,
};
use net_traits::request::Origin;
use net_traits::response::{Response, ResponseBody};
use parking_lot::{Mutex, RwLock};
use profile_traits::generic_callback::GenericCallback;
use rustc_hash::{FxHashMap, FxHashSet};
use servo_arc::Arc as ServoArc;
use servo_base::generic_channel::GenericSender;
use servo_url::ImmutableOrigin;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::mpsc::UnboundedSender as TokioSender;
use tokio::task::yield_now;
use uuid::Uuid;
use walkdir::WalkDir;

use crate::async_runtime::spawn_task;
use crate::embedder::NetToEmbedderMsg;
use crate::fetch::methods::{CancellationListener, Data, RangeRequestBounds};
use crate::protocols::get_range_request_bounds;

pub const FILE_CHUNK_SIZE: usize = 32768; // 32 KB

/// FileManagerStore's entry
struct FileStoreEntry {
    /// Origin of the entry's "creator"
    origin: ImmutableOrigin,
    /// Backend implementation
    file_impl: FileImpl,
    /// Number of FileID holders that the ID is used to
    /// index this entry in `FileManagerStore`.
    /// Reference holders include a FileStoreEntry or
    /// a script-side File-based Blob
    refs: AtomicUsize,
    /// UUIDs only become valid blob URIs when explicitly requested
    /// by the user with createObjectURL. Validity can be revoked as well.
    /// (The UUID is the one that maps to this entry in `FileManagerStore`)
    is_valid_url: AtomicBool,
    /// UUIDs of fetch instances that acquired an interest in this file,
    /// when the url was still valid.
    outstanding_tokens: FxHashSet<Uuid>,
}

/// Sanderling: a file that waits for the request of a navigation, see
/// [`FileManagerThreadMsg::HoldForNavigation`].
struct Held {
    origin: ImmutableOrigin,
    id: Uuid,
    token: Uuid,
}

/// How long one waits, and how many can: for one file, for one origin and for all.
const HOLD: Duration = Duration::from_secs(10);
const MOST_HELD: usize = 16;
const MOST_HELD_BY_ORIGIN: usize = 256;
const MOST_HELD_BY_ALL: usize = 4096;

#[derive(Clone)]
struct FileMetaData {
    path: PathBuf,
    size: u64,
}

/// File backend implementation
#[derive(Clone)]
enum FileImpl {
    /// Metadata of on-disk file
    MetaDataOnly(FileMetaData),
    /// In-memory Blob buffer object
    Memory(BlobBuf),
    /// A reference to parent entry in `FileManagerStore`,
    /// representing a sliced version of the parent entry data
    /// Sanderling: with the type of the part, which is not that of the whole.
    Sliced(Uuid, RelativePos, String),
}

#[derive(Clone)]
pub struct FileManager {
    embedder_proxy: GenericEmbedderProxy<NetToEmbedderMsg>,
    store: Arc<FileManagerStore>,
    blob_token_communicator: Arc<Mutex<BlobTokenCommunicator>>,
}

impl FileManager {
    pub fn new(
        embedder_proxy: GenericEmbedderProxy<NetToEmbedderMsg>,
        blob_token_communicator: Arc<Mutex<BlobTokenCommunicator>>,
    ) -> FileManager {
        FileManager {
            embedder_proxy,
            store: Arc::new(FileManagerStore::new()),
            blob_token_communicator,
        }
    }

    fn read_file(
        &self,
        sender: GenericCallback<FileManagerResult<ReadFileProgress>>,
        id: Uuid,
        origin: ImmutableOrigin,
    ) {
        let store = self.store.clone();
        spawn_task(async move {
            if let Err(e) = store.try_read_file(&sender, id, origin).await {
                let _ = sender.send(Err(FileManagerThreadError::BlobURLStoreError(e)));
            }
        });
    }

    pub(crate) fn get_token_for_file(&self, file_id: &Uuid, allow_revoked: bool) -> FileTokenCheck {
        self.store.get_token_for_file(file_id, allow_revoked)
    }

    pub(crate) fn get_token_for_navigation(&self, file_id: &Uuid, origin: &Origin) -> FileTokenCheck {
        self.store.get_token_for_navigation(file_id, origin)
    }

    pub(crate) fn invalidate_token(&self, token: &FileTokenCheck, file_id: &Uuid) {
        self.store.invalidate_token(token, file_id);
    }

    /// Read a file for the Fetch implementation.
    /// It gets the required headers synchronously and reads the actual content
    /// in a separate thread.
    #[expect(clippy::too_many_arguments)]
    pub(crate) fn fetch_file(
        &self,
        done_sender: &mut TokioSender<Data>,
        cancellation_listener: Arc<CancellationListener>,
        id: Uuid,
        file_token: &FileTokenCheck,
        origin: ImmutableOrigin,
        response: &mut Response,
        range: Option<Range>,
    ) -> Result<(), BlobURLStoreError> {
        self.fetch_blob_buf(
            done_sender,
            cancellation_listener,
            &id,
            file_token,
            &origin,
            BlobBounds::Unresolved(range),
            response,
        )
    }

    pub fn promote_memory(
        &self,
        id: Uuid,
        blob_buf: BlobBuf,
        set_valid: bool,
        origin: ImmutableOrigin,
    ) {
        self.store.promote_memory(id, blob_buf, set_valid, origin);
    }

    /// Message handler
    pub fn handle(&self, msg: FileManagerThreadMsg) {
        match msg {
            FileManagerThreadMsg::SelectFiles(control_id, file_picker_request, response_sender) => {
                let store = self.store.clone();
                let embedder = self.embedder_proxy.clone();
                spawn_task(async move {
                    let embedder_control_msg = store
                        .select_files(control_id, file_picker_request, embedder)
                        .await;
                    response_sender.send(embedder_control_msg).unwrap();
                });
            },
            FileManagerThreadMsg::ReadFile(sender, id, origin) => {
                self.read_file(sender, id, origin);
            },
            FileManagerThreadMsg::PromoteMemory(id, blob_buf, set_valid, origin) => {
                self.promote_memory(id, blob_buf, set_valid, origin);
            },
            FileManagerThreadMsg::AddSlicedURLEntry(id, rel_pos, type_string, sender, origin) => {
                self.store.add_sliced_url_entry(id, rel_pos, type_string, sender, origin);
            },
            FileManagerThreadMsg::DecRef(id, origin, sender) => {
                let _ = sender.send(self.store.dec_ref(&id, &origin));
            },
            FileManagerThreadMsg::RevokeBlobURL(id, origin, sender) => {
                let _ = sender.send(self.store.set_blob_url_validity(false, &id, &origin));
            },
            FileManagerThreadMsg::HoldForNavigation(id, origin) => {
                if let Some(token) = self.store.hold(&id, &origin) {
                    let store = self.store.clone();
                    spawn_task(async move {
                        tokio::time::sleep(HOLD).await;
                        store.stop_holding(token);
                    });
                }
            },
            FileManagerThreadMsg::ActivateBlobURL(id, sender, origin) => {
                let _ = sender.send(self.store.set_blob_url_validity(true, &id, &origin));
            },
            FileManagerThreadMsg::GetTokenForFile(id, sender) => {
                let token = match self.get_token_for_file(&id, false) {
                    FileTokenCheck::Required(token) => Some(token),
                    _ => None,
                };

                let communicator = self.blob_token_communicator.lock();
                let _ = sender.send(GetTokenForFileReply {
                    token,
                    revoke_sender: communicator.revoke_sender.clone(),
                    refresh_sender: communicator.refresh_token_sender.clone(),
                });
            },
            FileManagerThreadMsg::RevokeTokenForFile(token, id) => {
                self.invalidate_token(&FileTokenCheck::Required(token), &id);
            },
        }
    }

    pub fn fetch_file_in_chunks(
        &self,
        done_sender: &mut TokioSender<Data>,
        mut reader: impl BufRead + Send + 'static,
        res_body: ServoArc<Mutex<ResponseBody>>,
        cancellation_listener: Arc<CancellationListener>,
        range: RelativePos,
    ) {
        let done_sender = done_sender.clone();
        spawn_task(async move {
            loop {
                if cancellation_listener.cancelled() {
                    *res_body.lock() = ResponseBody::Done(vec![]);
                    let _ = done_sender.send(Data::Cancelled);
                    return;
                }
                let length = {
                    let buffer = reader.fill_buf().unwrap();
                    let mut buffer_len = buffer.len();
                    if let ResponseBody::Receiving(ref mut body) = *res_body.lock() {
                        let offset = usize::min(
                            {
                                if let Some(end) = range.end {
                                    // HTTP Range requests are specified with closed ranges,
                                    // while Rust uses half-open ranges. We add +1 here so
                                    // we don't skip the last requested byte.
                                    let remaining_bytes =
                                        end as usize - range.start as usize - body.len() + 1;
                                    if remaining_bytes <= FILE_CHUNK_SIZE {
                                        // This is the last chunk so we set buffer
                                        // len to 0 to break the reading loop.
                                        buffer_len = 0;
                                        remaining_bytes
                                    } else {
                                        FILE_CHUNK_SIZE
                                    }
                                } else {
                                    FILE_CHUNK_SIZE
                                }
                            },
                            buffer.len(),
                        );
                        let chunk = &buffer[0..offset];
                        body.extend_from_slice(chunk);
                        let _ = done_sender.send(Data::Payload(Bytes::copy_from_slice(chunk)));
                    }
                    buffer_len
                };
                if length == 0 {
                    let mut body = res_body.lock();
                    let completed_body = match *body {
                        ResponseBody::Receiving(ref mut body) => std::mem::take(body),
                        _ => vec![],
                    };
                    *body = ResponseBody::Done(completed_body);
                    let _ = done_sender.send(Data::Done);
                    break;
                }
                reader.consume(length);
                yield_now().await
            }
        });
    }

    #[expect(clippy::too_many_arguments)]
    fn fetch_blob_buf(
        &self,
        done_sender: &mut TokioSender<Data>,
        cancellation_listener: Arc<CancellationListener>,
        id: &Uuid,
        file_token: &FileTokenCheck,
        origin_in: &ImmutableOrigin,
        bounds: BlobBounds,
        response: &mut Response,
    ) -> Result<(), BlobURLStoreError> {
        let file_impl = self.store.get_impl(id, file_token, origin_in)?;
        /*
           Only Fetch Blob Range Request would have unresolved range, and only in that case we care about range header.
        */
        let mut is_range_requested = false;
        match file_impl {
            FileImpl::Memory(buf) => {
                let range = match bounds {
                    BlobBounds::Unresolved(range) => {
                        if range.is_some() {
                            is_range_requested = true;
                        }
                        get_range_request_bounds(range, buf.size)
                            .get_final(Some(buf.size))
                            .map_err(|_| BlobURLStoreError::InvalidRange)?
                            .to_abs_blob_range(buf.size as usize)
                    },
                    BlobBounds::Part(part) => part.to_abs_range(buf.size as usize),
                };
                let len = range.len() as u64;
                let content_range = if is_range_requested {
                    ContentRange::bytes(range.start as u64..range.end as u64, buf.size).ok()
                } else {
                    None
                };

                set_blob_response_headers(
                    &mut response.headers,
                    len,
                    buf.type_string.parse().ok(),
                    content_range,
                );

                let mut bytes = vec![];
                bytes.extend_from_slice(buf.bytes.index(range));

                let _ = done_sender.send(Data::Payload(Bytes::copy_from_slice(&bytes)));
                let _ = done_sender.send(Data::Done);

                Ok(())
            },
            FileImpl::MetaDataOnly(metadata) => {
                /* XXX: Snapshot state check (optional) https://w3c.github.io/FileAPI/#snapshot-state.
                        Concretely, here we create another file, and this file might not
                        has the same underlying file state (meta-info plus content) as the time
                        create_entry is called.
                */

                let file = File::open(&metadata.path)
                    .map_err(|e| BlobURLStoreError::External(e.to_string()))?;
                let mut is_range_requested = false;
                let mut length = metadata.size;
                let bounds = match bounds {
                    BlobBounds::Unresolved(range) => {
                        if range.is_some() {
                            is_range_requested = true;
                        }
                        get_range_request_bounds(range, metadata.size)
                    },
                    BlobBounds::Part(part) => {
                        let part = part.to_abs_range(metadata.size as usize);
                        length = part.len() as u64;
                        // These bounds include the last byte.
                        RangeRequestBounds::Final(RelativePos::from_opts(
                            Some(part.start as i64),
                            Some(part.end as i64 - 1),
                        ))
                    },
                };
                let range = bounds
                    .get_final(Some(metadata.size))
                    .map_err(|_| BlobURLStoreError::InvalidRange)?;

                let mut reader = BufReader::with_capacity(FILE_CHUNK_SIZE, file);
                if reader.seek(SeekFrom::Start(range.start as u64)).is_err() {
                    return Err(BlobURLStoreError::External(
                        "Unexpected method for blob".into(),
                    ));
                }

                let content_range = if is_range_requested {
                    let abs_range = range.to_abs_blob_range(metadata.size as usize);
                    ContentRange::bytes(abs_range.start as u64..abs_range.end as u64, metadata.size)
                        .ok()
                } else {
                    None
                };
                set_blob_response_headers(
                    &mut response.headers,
                    length,
                    mime_guess::from_path(metadata.path).first(),
                    content_range,
                );

                // Sanderling: an empty part has no last byte.
                if length == 0 {
                    *response.body.lock() = ResponseBody::Done(vec![]);
                    let _ = done_sender.send(Data::Done);
                    return Ok(());
                }

                self.fetch_file_in_chunks(
                    &mut done_sender.clone(),
                    reader,
                    response.body.clone(),
                    cancellation_listener,
                    range,
                );

                Ok(())
            },
            FileImpl::Sliced(parent_id, inner_rel_pos, type_string) => {
                // Next time we don't need to check validity since
                // we have already done that for requesting URL if necessary.
                self.fetch_blob_buf(
                    done_sender,
                    cancellation_listener,
                    &parent_id,
                    file_token,
                    origin_in,
                    BlobBounds::Part(inner_rel_pos),
                    response,
                )?;
                let mime = type_string.parse().ok();
                set_blob_content_type(&mut response.headers, mime);
                Ok(())
            },
        }
    }
}

enum BlobBounds {
    Unresolved(Option<Range>),
    /// Sanderling: for a part of a blob. Unlike the bounds of a request, it ends before its `end`.
    Part(RelativePos),
}

/// File manager's data store. It maintains a thread-safe mapping
/// from FileID to FileStoreEntry which might have different backend implementation.
/// Access to the content is encapsulated as methods of this struct.
struct FileManagerStore {
    entries: RwLock<FxHashMap<Uuid, FileStoreEntry>>,
    /// Sanderling: in the order in which they came.
    held: Mutex<Vec<Held>>,
}

impl FileManagerStore {
    fn new() -> Self {
        FileManagerStore {
            entries: RwLock::new(FxHashMap::default()),
            held: Mutex::default(),
        }
    }

    /// Copy out the file backend implementation content
    fn get_impl(
        &self,
        id: &Uuid,
        file_token: &FileTokenCheck,
        origin_in: &ImmutableOrigin,
    ) -> Result<FileImpl, BlobURLStoreError> {
        match self.entries.read().get(id) {
            Some(entry) => {
                if *origin_in != entry.origin {
                    Err(BlobURLStoreError::InvalidOrigin)
                } else {
                    match file_token {
                        FileTokenCheck::NotRequired => Ok(entry.file_impl.clone()),
                        FileTokenCheck::Required(token) => {
                            if entry.outstanding_tokens.contains(token) {
                                return Ok(entry.file_impl.clone());
                            }
                            Err(BlobURLStoreError::InvalidFileID)
                        },
                        FileTokenCheck::ShouldFail => Err(BlobURLStoreError::InvalidFileID),
                    }
                }
            },
            None => Err(BlobURLStoreError::InvalidFileID),
        }
    }

    fn invalidate_token(&self, token: &FileTokenCheck, file_id: &Uuid) {
        let FileTokenCheck::Required(token) = token else {
            return;
        };
        let mut entries = self.entries.write();
        let mut next = Some(*file_id);
        // Sanderling: whether a part that held on to the next one is gone.
        let mut drop_reference = false;
        // Sanderling: first the part, then the whole.
        while let Some(file_id) = next.take() {
            let Some(entry) = entries.get_mut(&file_id) else {
                return;
            };
            entry.outstanding_tokens.remove(token);
            if drop_reference {
                entry.refs.fetch_sub(1, Ordering::Release);
            }

            // Check if there are references left.
            let zero_refs = entry.refs.load(Ordering::Acquire) == 0;

            // Check if no other fetch has acquired a token for this file.
            let no_outstanding_tokens = entry.outstanding_tokens.is_empty();

            // Check if there is still a blob URL outstanding.
            let valid = entry.is_valid_url.load(Ordering::Acquire);

            if let FileImpl::Sliced(parent_id, ..) = entry.file_impl {
                next = Some(parent_id);
            }

            // Can we remove this file?
            drop_reference = zero_refs && no_outstanding_tokens && !valid;
            if drop_reference {
                entries.remove(&file_id);
            }
        }
    }

    /// Sanderling: see [`FileManagerThreadMsg::HoldForNavigation`]. Only the origin of a file can have
    /// it held.
    fn hold(&self, id: &Uuid, origin: &ImmutableOrigin) -> Option<Uuid> {
        if !self.entries.read().get(id).is_some_and(|entry| entry.origin == *origin) {
            return None;
        }
        let mut held = self.held.lock();
        if held.len() >= MOST_HELD_BY_ALL ||
            held.iter().filter(|held| held.origin == *origin).count() >= MOST_HELD_BY_ORIGIN ||
            held.iter().filter(|held| held.id == *id).count() >= MOST_HELD
        {
            return None;
        }
        let FileTokenCheck::Required(token) = self.get_token_for_file(id, false) else {
            return None;
        };
        held.push(Held {
            origin: origin.clone(),
            id: *id,
            token,
        });
        Some(token)
    }

    fn stop_holding(&self, token: Uuid) {
        let mut held = self.held.lock();
        let place = held.iter().position(|held| held.token == token);
        let Some(Held { id, .. }) = place.map(|place| held.remove(place)) else {
            return;
        };
        drop(held);
        self.invalidate_token(&FileTokenCheck::Required(token), &id);
    }

    /// Sanderling: the request of a navigation takes what was held for it. From then on the token
    /// ends with the request, as all others do.
    fn get_token_for_navigation(&self, file_id: &Uuid, origin: &Origin) -> FileTokenCheck {
        let is_from = |held: &Held| matches!(origin, Origin::Origin(origin) if held.origin == *origin);
        let mut held = self.held.lock();
        let place = held
            .iter()
            .position(|held| held.id == *file_id && is_from(held));
        match place.map(|place| held.remove(place)) {
            Some(held) => FileTokenCheck::Required(held.token),
            None => self.get_token_for_file(file_id, false),
        }
    }

    pub(crate) fn get_token_for_file(&self, file_id: &Uuid, allow_revoked: bool) -> FileTokenCheck {
        let mut entries = self.entries.write();
        let parent_id = match entries.get(file_id) {
            Some(entry) => {
                if let FileImpl::Sliced(ref parent_id, ..) = entry.file_impl {
                    Some(*parent_id)
                } else {
                    None
                }
            },
            None => return FileTokenCheck::ShouldFail,
        };
        // Changed for Sanderling: what counts for a part is its own address. The whole often has
        // none. Both keep the token, as the part is read first and then the whole.
        let token = Uuid::new_v4();
        if let Some(entry) = entries.get_mut(file_id) {
            if !allow_revoked && !entry.is_valid_url.load(Ordering::Acquire) {
                log::warn!("Refusing to grant token for revoked blob url: {file_id:?}");
                return FileTokenCheck::ShouldFail;
            }
            entry.outstanding_tokens.insert(token);
        }
        if let Some(parent_id) = parent_id {
            let Some(parent) = entries.get_mut(&parent_id) else {
                return FileTokenCheck::ShouldFail;
            };
            parent.outstanding_tokens.insert(token);
        }
        FileTokenCheck::Required(token)
    }

    fn insert(&self, id: Uuid, entry: FileStoreEntry) {
        self.entries.write().insert(id, entry);
    }

    fn remove(&self, id: &Uuid) {
        self.entries.write().remove(id);
    }

    fn inc_ref(&self, id: &Uuid, origin_in: &ImmutableOrigin) -> Result<(), BlobURLStoreError> {
        match self.entries.read().get(id) {
            Some(entry) => {
                if entry.origin == *origin_in {
                    entry.refs.fetch_add(1, Ordering::Relaxed);
                    Ok(())
                } else {
                    Err(BlobURLStoreError::InvalidOrigin)
                }
            },
            None => Err(BlobURLStoreError::InvalidFileID),
        }
    }

    fn add_sliced_url_entry(
        &self,
        parent_id: Uuid,
        rel_pos: RelativePos,
        type_string: String,
        sender: GenericSender<Result<Uuid, BlobURLStoreError>>,
        origin_in: ImmutableOrigin,
    ) {
        // Sanderling: a part of a part points to the whole, so that there is only one range to apply.
        let outer = match self.entries.read().get(&parent_id) {
            Some(entry) if entry.origin == origin_in => match entry.file_impl {
                FileImpl::Sliced(whole_id, outer, _) => Some((whole_id, outer)),
                _ => None,
            },
            _ => None,
        };
        let (parent_id, rel_pos) = match outer {
            Some((whole_id, outer)) => (whole_id, rel_pos.slice_inner(&outer)),
            None => (parent_id, rel_pos),
        };
        match self.inc_ref(&parent_id, &origin_in) {
            Ok(_) => {
                let new_id = Uuid::new_v4();
                self.insert(
                    new_id,
                    FileStoreEntry {
                        origin: origin_in,
                        file_impl: FileImpl::Sliced(parent_id, rel_pos, type_string),
                        refs: AtomicUsize::new(1),
                        // Valid here since AddSlicedURLEntry implies URL creation
                        // from a BlobImpl::Sliced
                        is_valid_url: AtomicBool::new(true),
                        outstanding_tokens: Default::default(),
                    },
                );

                // We assume that the returned id will be held by BlobImpl::File
                let _ = sender.send(Ok(new_id));
            },
            Err(e) => {
                let _ = sender.send(Err(e));
            },
        }
    }

    async fn select_files(
        &self,
        control_id: EmbedderControlId,
        file_picker_request: FilePickerRequest,
        embedder_proxy: GenericEmbedderProxy<NetToEmbedderMsg>,
    ) -> EmbedderControlResponse {
        let (sender, receiver) = tokio::sync::oneshot::channel();

        let origin = file_picker_request.origin.clone();
        embedder_proxy.send(NetToEmbedderMsg::SelectFiles(
            control_id,
            file_picker_request,
            sender,
        ));

        let paths = match receiver.await {
            Ok(Some(result)) => result,
            Ok(None) => {
                return EmbedderControlResponse::FilePicker(None);
            },
            Err(error) => {
                warn!("Failed to receive files from embedder ({:?}).", error);
                return EmbedderControlResponse::FilePicker(None);
            },
        };

        let mut files = Vec::with_capacity(paths.len());
        let mut failed = false;
        for path in paths {
            if let Err(error) = self.create_entries(&path, origin.clone(), &mut files) {
                failed = true;
                warn!("Failed to create entries for selected path: {error:?}");
            }
        }

        // From <https://w3c.github.io/webdriver/#dfn-element-send-keys>:
        //
        // > Step 8.5: Verify that each file given by the user exists. If any do not,
        // > return error with error code invalid argument.
        //
        // WebDriver expects that if any of the files isn't found we don't select any files.
        if failed {
            for file in files.iter() {
                self.remove(&file.id);
            }
            return EmbedderControlResponse::FilePicker(Some(Vec::new()));
        }

        EmbedderControlResponse::FilePicker(Some(files))
    }

    /// Appends the entries for `path`, expanding a directory into its files.
    ///
    /// <https://wicg.github.io/entries-api/#html-forms>
    fn create_entries(
        &self,
        path: &Path,
        origin: ImmutableOrigin,
        files: &mut Vec<SelectedFile>,
    ) -> Result<(), FileManagerThreadError> {
        if !path.is_dir() {
            files.push(self.create_entry(path, origin, None)?);
            return Ok(());
        }
        let root_name = path
            .file_name()
            .ok_or(FileManagerThreadError::FileSystemError(
                "Invalid filepath".to_string(),
            ))?;
        let entries = walk_directory(path);
        files.reserve(entries.len());
        for (path, relative_path) in entries {
            // A relative path starts from, and includes, the selected directory.
            let relative_path = Path::new(root_name).join(relative_path);
            // Paths in the entries API always use "/" as separator.
            let relative_path = relative_path.to_string_lossy().replace('\\', "/");
            files.push(self.create_entry(&path, origin.clone(), Some(relative_path))?);
        }
        Ok(())
    }

    fn create_entry(
        &self,
        file_path: &Path,
        origin: ImmutableOrigin,
        relative_path: Option<String>,
    ) -> Result<SelectedFile, FileManagerThreadError> {
        use net_traits::filemanager_thread::FileManagerThreadError::FileSystemError;

        let metadata = file_path
            .metadata()
            .map_err(|e| FileSystemError(e.to_string()))?;
        let modified = metadata
            .modified()
            .map_err(|e| FileSystemError(e.to_string()))?;
        let file_size = metadata.len();
        let file_name = file_path
            .file_name()
            .ok_or(FileSystemError("Invalid filepath".to_string()))?;

        let file_impl = FileImpl::MetaDataOnly(FileMetaData {
            path: file_path.to_path_buf(),
            size: file_size,
        });

        let id = Uuid::new_v4();

        self.insert(
            id,
            FileStoreEntry {
                origin,
                file_impl,
                refs: AtomicUsize::new(1),
                // Invalid here since create_entry is called by file selection
                is_valid_url: AtomicBool::new(false),
                outstanding_tokens: Default::default(),
            },
        );

        let filename_path = Path::new(file_name);
        let type_string = match mime_guess::from_path(filename_path).first() {
            Some(x) => format!("{}", x),
            None => String::new(),
        };

        Ok(SelectedFile {
            id,
            filename: filename_path.to_path_buf(),
            modified,
            size: file_size,
            type_string,
            relative_path,
        })
    }

    async fn get_blob_buf(
        &self,
        sender: &GenericCallback<FileManagerResult<ReadFileProgress>>,
        id: &Uuid,
        file_token: &FileTokenCheck,
        origin_in: &ImmutableOrigin,
        rel_pos: RelativePos,
    ) -> Result<(), BlobURLStoreError> {
        let file_impl = self.get_impl(id, file_token, origin_in)?;
        match file_impl {
            FileImpl::Memory(buf) => {
                let range = rel_pos.to_abs_range(buf.size as usize);
                let buf = BlobBuf {
                    filename: None,
                    type_string: buf.type_string,
                    size: range.len() as u64,
                    bytes: buf.bytes.index(range).to_vec(),
                };

                let _ = sender.send(Ok(ReadFileProgress::Meta(buf)));
                let _ = sender.send(Ok(ReadFileProgress::EOF));

                Ok(())
            },
            FileImpl::MetaDataOnly(metadata) => {
                /* XXX: Snapshot state check (optional) https://w3c.github.io/FileAPI/#snapshot-state.
                        Concretely, here we create another file, and this file might not
                        has the same underlying file state (meta-info plus content) as the time
                        create_entry is called.
                */

                let opt_filename = metadata
                    .path
                    .file_name()
                    .and_then(|osstr| osstr.to_str())
                    .map(|s| s.to_string());

                let mime = mime_guess::from_path(&metadata.path).first();
                let range = rel_pos.to_abs_range(metadata.size as usize);

                let mut file = tokio::fs::File::open(&metadata.path)
                    .await
                    .map_err(|e| BlobURLStoreError::External(e.to_string()))?;
                let seeked_start = file
                    .seek(SeekFrom::Start(range.start as u64))
                    .await
                    .map_err(|e| BlobURLStoreError::External(e.to_string()))?;

                if seeked_start == (range.start as u64) {
                    let type_string = match mime {
                        Some(x) => format!("{}", x),
                        None => String::new(),
                    };

                    read_file_in_chunks(sender, file, range.len(), opt_filename, type_string).await;
                    Ok(())
                } else {
                    Err(BlobURLStoreError::InvalidEntry)
                }
            },
            FileImpl::Sliced(parent_id, inner_rel_pos, _) => {
                // Next time we don't need to check validity since
                // we have already done that for requesting URL if necessary
                Box::pin(self.get_blob_buf(
                    sender,
                    &parent_id,
                    file_token,
                    origin_in,
                    rel_pos.slice_inner(&inner_rel_pos),
                ))
                .await
            },
        }
    }

    // Convenient wrapper over get_blob_buf
    async fn try_read_file(
        &self,
        sender: &GenericCallback<FileManagerResult<ReadFileProgress>>,
        id: Uuid,
        origin_in: ImmutableOrigin,
    ) -> Result<(), BlobURLStoreError> {
        self.get_blob_buf(
            sender,
            &id,
            &FileTokenCheck::NotRequired,
            &origin_in,
            RelativePos::full_range(),
        )
        .await
    }

    fn dec_ref(&self, id: &Uuid, origin_in: &ImmutableOrigin) -> Result<(), BlobURLStoreError> {
        let (do_remove, opt_parent_id) = match self.entries.read().get(id) {
            Some(entry) => {
                if entry.origin == *origin_in {
                    let old_refs = entry.refs.fetch_sub(1, Ordering::Release);

                    if old_refs > 1 {
                        // not the last reference, no need to touch parent
                        (false, None)
                    } else {
                        // last reference, and if it has a reference to parent id
                        // dec_ref on parent later if necessary
                        let is_valid = entry.is_valid_url.load(Ordering::Acquire);

                        // Check if no fetch has acquired a token for this file.
                        let no_outstanding_tokens = entry.outstanding_tokens.is_empty();

                        // Can we remove this file?
                        let do_remove = !is_valid && no_outstanding_tokens;

                        if let FileImpl::Sliced(ref parent_id, ..) = entry.file_impl {
                            (do_remove, Some(*parent_id))
                        } else {
                            (do_remove, None)
                        }
                    }
                } else {
                    return Err(BlobURLStoreError::InvalidOrigin);
                }
            },
            None => return Err(BlobURLStoreError::InvalidFileID),
        };

        // Trigger removing if its last reference is gone and it is
        // not a part of a valid Blob URL
        if do_remove {
            atomic::fence(Ordering::Acquire);
            self.remove(id);

            if let Some(parent_id) = opt_parent_id {
                return self.dec_ref(&parent_id, origin_in);
            }
        }

        Ok(())
    }

    fn promote_memory(
        &self,
        id: Uuid,
        blob_buf: BlobBuf,
        set_valid: bool,
        origin: ImmutableOrigin,
    ) {
        self.insert(
            id,
            FileStoreEntry {
                origin,
                file_impl: FileImpl::Memory(blob_buf),
                refs: AtomicUsize::new(1),
                is_valid_url: AtomicBool::new(set_valid),
                outstanding_tokens: Default::default(),
            },
        );
    }

    fn set_blob_url_validity(
        &self,
        validity: bool,
        id: &Uuid,
        origin_in: &ImmutableOrigin,
    ) -> Result<(), BlobURLStoreError> {
        let (do_remove, opt_parent_id, res) = match self.entries.read().get(id) {
            Some(entry) => {
                if entry.origin == *origin_in {
                    entry.is_valid_url.store(validity, Ordering::Release);

                    if !validity {
                        // Check if it is the last possible reference
                        // since refs only accounts for blob id holders
                        // and store entry id holders
                        let zero_refs = entry.refs.load(Ordering::Acquire) == 0;

                        // Check if no fetch has acquired a token for this file.
                        let no_outstanding_tokens = entry.outstanding_tokens.is_empty();

                        // Can we remove this file?
                        let do_remove = zero_refs && no_outstanding_tokens;

                        if let FileImpl::Sliced(ref parent_id, ..) = entry.file_impl {
                            (do_remove, Some(*parent_id), Ok(()))
                        } else {
                            (do_remove, None, Ok(()))
                        }
                    } else {
                        (false, None, Ok(()))
                    }
                } else {
                    (false, None, Err(BlobURLStoreError::InvalidOrigin))
                }
            },
            None => (false, None, Err(BlobURLStoreError::InvalidFileID)),
        };

        if do_remove {
            atomic::fence(Ordering::Acquire);
            self.remove(id);

            if let Some(parent_id) = opt_parent_id {
                return self.dec_ref(&parent_id, origin_in);
            }
        }
        res
    }
}

async fn read_file_in_chunks(
    sender: &GenericCallback<FileManagerResult<ReadFileProgress>>,
    mut file: tokio::fs::File,
    size: usize,
    opt_filename: Option<String>,
    type_string: String,
) {
    // First chunk
    let mut buf = vec![0; FILE_CHUNK_SIZE];
    match file.read(&mut buf).await {
        Ok(n) => {
            buf.truncate(n);
            let blob_buf = BlobBuf {
                filename: opt_filename,
                type_string,
                size: size as u64,
                bytes: buf,
            };
            let _ = sender.send(Ok(ReadFileProgress::Meta(blob_buf)));
        },
        Err(e) => {
            let _ = sender.send(Err(FileManagerThreadError::FileSystemError(e.to_string())));
            return;
        },
    }

    // Send the remaining chunks
    loop {
        let mut buf = vec![0; FILE_CHUNK_SIZE];
        match file.read(&mut buf).await {
            Ok(0) => {
                let _ = sender.send(Ok(ReadFileProgress::EOF));
                return;
            },
            Ok(n) => {
                buf.truncate(n);
                let _ = sender.send(Ok(ReadFileProgress::Partial(buf)));
            },
            Err(e) => {
                let _ = sender.send(Err(FileManagerThreadError::FileSystemError(e.to_string())));
                return;
            },
        }
    }
}

fn set_blob_response_headers(
    headers: &mut HeaderMap,
    content_length: u64,
    mime: Option<Mime>,
    content_range: Option<ContentRange>,
) {
    headers.typed_insert(ContentLength(content_length));
    if let Some(content_range) = content_range {
        headers.typed_insert(content_range);
    }
    set_blob_content_type(headers, mime);
}

fn set_blob_content_type(headers: &mut HeaderMap, mime: Option<Mime>) {
    // Changed for Sanderling: a page can give a Blob a type that no header can have.
    // One without a type has an empty one here.
    let mime = mime.as_ref().map_or("", |mime| mime.as_ref());
    if let Ok(value) = HeaderValue::from_str(mime) {
        headers.insert(CONTENT_TYPE, value);
    }
}

/// Returns `(absolute path, path relative to root)` for each regular file under `root`.
fn walk_directory(root: &Path) -> Vec<(PathBuf, PathBuf)> {
    let mut files = Vec::new();
    for entry in WalkDir::new(root) {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                warn!("Skipping an unreadable entry while walking a directory: {error}");
                continue;
            },
        };
        if entry.file_type().is_file() {
            let relative_path = entry
                .path()
                .strip_prefix(root)
                .expect("walked entries are under root");
            files.push((entry.path().to_path_buf(), relative_path.to_path_buf()));
        }
    }
    files
}

#[cfg(test)]
mod tests {
    use net_traits::blob_url_store::BlobBuf;
    use net_traits::request::Origin;
    use servo_url::{ImmutableOrigin, ServoUrl};
    use uuid::Uuid;

    use super::{FileManagerStore, FileTokenCheck, MOST_HELD, MOST_HELD_BY_ORIGIN};

    #[test]
    fn a_file_waits_for_one_navigation_of_its_origin() {
        let origin = |url| ServoUrl::parse(url).unwrap().origin();
        let (own, other) = (origin("https://a.com/"), origin("https://b.com/"));
        let store = FileManagerStore::new();
        let add = || {
            let id = Uuid::new_v4();
            let file = BlobBuf {
                filename: None,
                type_string: String::new(),
                size: 1,
                bytes: vec![1],
            };
            store.promote_memory(id, file, true, own.clone());
            id
        };
        // The address is taken back, and the page has let go of the file.
        let take_back = |id| {
            store.set_blob_url_validity(false, &id, &own).unwrap();
            store.dec_ref(&id, &own).unwrap();
        };
        let is_there = |id| store.entries.read().contains_key(&id);
        let ask = |id, origin: &ImmutableOrigin| {
            match store.get_token_for_navigation(&id, &Origin::Origin(origin.clone())) {
                FileTokenCheck::Required(token) => Some(token),
                _ => None,
            }
        };

        let id = add();
        assert!(store.hold(&id, &other).is_none());
        store.hold(&id, &own).unwrap();
        take_back(id);
        assert!(is_there(id));
        // Nothing else gets it, and it cannot be held again.
        assert!(matches!(store.get_token_for_file(&id, false), FileTokenCheck::ShouldFail));
        assert!(store.hold(&id, &own).is_none());
        assert_eq!(ask(id, &other), None);
        let token = ask(id, &own).unwrap();
        assert_eq!(ask(id, &own), None);
        // That it waited long enough means nothing for a request that has begun.
        store.stop_holding(token);
        assert!(is_there(id));
        store.invalidate_token(&FileTokenCheck::Required(token), &id);
        assert!(!is_there(id));

        // A navigation that never comes.
        let id = add();
        let token = store.hold(&id, &own).unwrap();
        take_back(id);
        store.stop_holding(token);
        assert!(!is_there(id));

        // No page holds any number of files.
        let id = add();
        let count = (0..99).filter(|_| store.hold(&id, &own).is_some()).count();
        assert_eq!(count, MOST_HELD);
        let count = (0..999).filter(|_| store.hold(&add(), &own).is_some()).count();
        assert_eq!(count, MOST_HELD_BY_ORIGIN - MOST_HELD);
    }
}
