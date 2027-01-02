/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cmp::{max, min};
use std::ops::Range;

use embedder_traits::{EmbedderControlId, EmbedderControlResponse, FilePickerRequest};
use malloc_size_of_derive::MallocSizeOf;
use num_traits::ToPrimitive;
use profile_traits::generic_callback::GenericCallback;
use serde::{Deserialize, Serialize};
use servo_base::generic_channel::GenericSender;
use servo_url::ImmutableOrigin;
use uuid::Uuid;

use crate::CoreResourceMsg;
use crate::blob_url_store::{BlobBuf, BlobURLStoreError};

/// A token modulating access to a file for a blob URL.
#[derive(Clone, Debug)]
pub enum FileTokenCheck {
    /// Checking against a token not required,
    /// used for accessing a file
    /// that isn't linked to from a blob URL.
    NotRequired,
    /// Checking against token required.
    Required(Uuid),
    /// Request should always fail,
    /// used for cases when a check is required,
    /// but no token could be acquired.
    ShouldFail,
}

/// Relative slice positions of a sequence,
/// whose semantic should be consistent with (start, end) parameters in
/// <https://w3c.github.io/FileAPI/#dfn-slice>
#[derive(Clone, Copy, Debug, Deserialize, MallocSizeOf, Serialize)]
pub struct RelativePos {
    /// Relative to first byte if non-negative,
    /// relative to one past last byte if negative,
    pub start: i64,
    /// Relative offset from first byte if Some(non-negative),
    /// relative to one past last byte if Some(negative),
    /// None if one past last byte
    pub end: Option<i64>,
}

impl RelativePos {
    /// Full range from start to end
    pub fn full_range() -> RelativePos {
        RelativePos {
            start: 0,
            end: None,
        }
    }

    /// Instantiate optional slice position parameters
    pub fn from_opts(start: Option<i64>, end: Option<i64>) -> RelativePos {
        RelativePos {
            start: start.unwrap_or(0),
            end,
        }
    }

    /// The place of this part of `outer` in what `outer` is a part of.
    ///
    /// Sanderling: never more than what `outer` has, if that is given from the start, as it always
    /// is by `GlobalScope::create_sliced_url_id`.
    pub fn slice_inner(&self, outer: &RelativePos) -> RelativePos {
        if let Some(end) = outer.end &&
            (0..=end).contains(&outer.start)
        {
            let range = self.to_abs_range((end - outer.start) as usize);
            return RelativePos {
                start: outer.start + range.start as i64,
                end: Some(outer.start + range.end as i64),
            };
        }
        RelativePos {
            start: outer.start.saturating_add(self.start),
            end: match self.end {
                Some(end) if end >= 0 => Some(outer.start.saturating_add(end)),
                Some(end) => Some(end),
                None => outer.end,
            },
        }
    }

    /// Compute absolute range by giving the total size
    /// <https://w3c.github.io/FileAPI/#slice-method-algo>
    pub fn to_abs_range(&self, size: usize) -> Range<usize> {
        let size = size as i64;

        let start = {
            if self.start < 0 {
                max(size + self.start, 0)
            } else {
                min(self.start, size)
            }
        };

        let end = match self.end {
            Some(rel_end) => {
                if rel_end < 0 {
                    max(size + rel_end, 0)
                } else {
                    min(rel_end, size)
                }
            },
            None => size,
        };

        let span: i64 = max(end - start, 0);

        Range {
            start: start.to_usize().unwrap(),
            end: (start + span).to_usize().unwrap(),
        }
    }

    // Per <https://fetch.spec.whatwg.org/#concept-scheme-fetch> step 3.blob.14.8:
    // "A range header denotes an inclusive byte range, while the slice blob algorithm input range does not.
    // To use the slice blob algorithm, we have to increment rangeEnd."
    pub fn to_abs_blob_range(&self, size: usize) -> Range<usize> {
        let orig_range = self.to_abs_range(size);
        let start = orig_range.start;
        let end = usize::min(orig_range.end + 1, size);
        Range { start, end }
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub enum FileManagerThreadMsg {
    /// Select a file or files.
    SelectFiles(
        EmbedderControlId,
        FilePickerRequest,
        GenericCallback<EmbedderControlResponse>,
    ),

    /// Read FileID-indexed file in chunks, optionally check URL validity based on boolean flag
    ReadFile(
        GenericCallback<FileManagerResult<ReadFileProgress>>,
        Uuid,
        ImmutableOrigin,
    ),

    /// Add an entry as promoted memory-based blob
    PromoteMemory(Uuid, BlobBuf, bool, ImmutableOrigin),

    /// Add a sliced entry pointing to the parent FileID, and send back the associated FileID
    /// as part of a valid Blob URL
    AddSlicedURLEntry(
        Uuid,
        RelativePos,
        /// Sanderling: the type of the part, which is not that of the whole.
        String,
        GenericSender<Result<Uuid, BlobURLStoreError>>,
        ImmutableOrigin,
    ),

    /// Decrease reference count and send back the acknowledgement
    DecRef(
        Uuid,
        ImmutableOrigin,
        GenericSender<Result<(), BlobURLStoreError>>,
    ),

    /// Sanderling: a page sends a window or a frame to this address. It can take the address back
    /// before the request for it comes, which is made elsewhere.
    HoldForNavigation(Uuid, ImmutableOrigin),

    /// Activate an internal FileID so it becomes valid as part of a Blob URL
    ActivateBlobURL(
        Uuid,
        GenericSender<Result<(), BlobURLStoreError>>,
        ImmutableOrigin,
    ),

    /// Revoke Blob URL and send back the acknowledgement
    RevokeBlobURL(
        Uuid,
        ImmutableOrigin,
        GenericSender<Result<(), BlobURLStoreError>>,
    ),

    GetTokenForFile(Uuid, GenericSender<GetTokenForFileReply>),
    RevokeTokenForFile(Uuid, Uuid),
}

#[derive(Debug, Deserialize, Serialize)]
pub struct GetTokenForFileReply {
    pub token: Option<Uuid>,
    pub revoke_sender: GenericSender<CoreResourceMsg>,
    pub refresh_sender: GenericSender<CoreResourceMsg>,
}

#[derive(Debug, Deserialize, Serialize)]
pub enum ReadFileProgress {
    Meta(BlobBuf),
    Partial(Vec<u8>),
    EOF,
}

pub type FileManagerResult<T> = Result<T, FileManagerThreadError>;

#[derive(Debug, Deserialize, Serialize)]
pub enum FileManagerThreadError {
    /// The selection action is invalid due to exceptional reason
    InvalidSelection,
    /// The selection action is cancelled by user
    UserCancelled,
    /// Errors returned from file system request
    FileSystemError(String),
    /// Blob URL Store error
    BlobURLStoreError(BlobURLStoreError),
}

#[cfg(test)]
mod tests {
    use super::RelativePos;

    #[test]
    fn a_part_of_a_part_has_no_more_than_that() {
        let outer = RelativePos::from_opts(Some(10), Some(20));
        let part = |start, end| {
            let range = RelativePos::from_opts(start, end).slice_inner(&outer);
            range.to_abs_range(36)
        };
        assert_eq!(part(None, None), 10..20);
        assert_eq!(part(Some(0), Some(5)), 10..15);
        assert_eq!(part(Some(-5), None), 15..20);
        assert_eq!(part(Some(-99), Some(-7)), 10..13);
        assert_eq!(part(Some(3), Some(99)), 13..20);
        assert_eq!(part(Some(i64::MIN), Some(i64::MAX)), 10..20);
        assert!(part(Some(99), None).is_empty());
        assert!(part(Some(5), Some(2)).is_empty());
        let rest = RelativePos::from_opts(Some(30), None);
        let part = RelativePos::from_opts(Some(0), Some(3)).slice_inner(&rest);
        assert_eq!(part.to_abs_range(36), 30..33);
    }
}
