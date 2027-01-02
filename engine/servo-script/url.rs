/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use net_traits::CoreResourceMsg;
use net_traits::blob_url_store::{BlobResolver, UrlWithBlobClaim, parse_blob_url};
use net_traits::filemanager_thread::FileManagerThreadMsg;
use servo_base::generic_channel::GenericSend;
use servo_constellation_traits::{LoadData, LoadOrigin};
use servo_url::ServoUrl;

use crate::dom::globalscope::GlobalScope;

pub(crate) fn ensure_blob_referenced_by_url_is_kept_alive(
    global: &GlobalScope,
    url: ServoUrl,
) -> UrlWithBlobClaim {
    match UrlWithBlobClaim::for_url(url) {
        Ok(lock) => lock,
        Err(url) => {
            let token = BlobResolver {
                origin: global.origin().immutable().clone(),
                resource_threads: global.resource_threads(),
            }
            .acquire_blob_token_for(&url);

            UrlWithBlobClaim::new(url, token)
        },
    }
}

/// Sanderling: pages open a window for a blob and take its address back right away. The request for it
/// is made by another thread or process, so the blob is held for it.
pub(crate) fn hold_blob_for_navigation(global: &GlobalScope, load_data: &LoadData) {
    if load_data.url.scheme() == "blob" &&
        let LoadOrigin::Script(origin) = &load_data.load_origin &&
        let Ok(id) = parse_blob_url(&load_data.url)
    {
        let origin = origin.immutable().clone();
        let message = FileManagerThreadMsg::HoldForNavigation(id, origin);
        let _ = global
            .resource_threads()
            .send(CoreResourceMsg::ToFileManager(message));
    }
}
