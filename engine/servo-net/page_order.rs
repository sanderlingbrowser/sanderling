/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: images wait for the stylesheets and scripts of their page.
//!
//! All files of a page are known after the first look at it. Asked for at the same time, dozens of
//! images share the internet connection with the few files without which nothing can be shown. The
//! `Priority` header helps only where the server cares, and not between servers. Other browsers
//! hold images back as well.

use std::sync::LazyLock;
use std::time::Duration;

use futures::future::join_all;
use net_traits::request::{Destination, Request, RequestBuilder, RequestId};
use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use servo_base::id::PipelineId;
use smallvec::SmallVec;
use tokio::sync::watch;
use tokio::time::timeout;

use crate::http_cache::is_early_request;

/// Without its stylesheets a page shows nothing at all.
const LIMIT_FOR_STYLESHEETS: Duration = Duration::from_secs(3);

/// It is not known here which scripts the page waits for, and which can come later.
const LIMIT_FOR_SCRIPTS: Duration = Duration::from_millis(500);

/// The first ones do not wait. The most important image often comes first.
const IMAGES_WITHOUT_WAITING: usize = 2;

#[derive(Default)]
struct Page {
    /// One for each file, closed when that has arrived.
    stylesheets: Vec<watch::Receiver<()>>,
    scripts: Vec<watch::Receiver<()>>,
    /// Images that do not wait.
    first_images: SmallVec<[RequestId; IMAGES_WITHOUT_WAITING]>,
}

static PAGES: LazyLock<Mutex<FxHashMap<PipelineId, Page>>> = LazyLock::new(Mutex::default);

/// A stylesheet or a script on its way. Images wait as long as this exists.
pub(crate) struct ImportantFile {
    page: PipelineId,
    arrived: Option<watch::Sender<()>>,
}

impl ImportantFile {
    /// Call this for every request, in the order in which the page makes them.
    ///
    /// `None` if images need not wait for this. That is so for scripts that were not asked for
    /// early: those come from other scripts, or the page waits for them anyway.
    pub(crate) fn new(request: &RequestBuilder) -> Option<Self> {
        let page = request.pipeline_id?;
        let mut pages = PAGES.lock();
        let list = match request.destination {
            Destination::Style => &mut pages.entry(page).or_default().stylesheets,
            Destination::Script if is_early_request(request.id) => {
                &mut pages.entry(page).or_default().scripts
            },
            Destination::Image => {
                if let Some(page) = pages.get_mut(&page) &&
                    page.first_images.len() < IMAGES_WITHOUT_WAITING
                {
                    page.first_images.push(request.id);
                }
                return None;
            },
            _ => return None,
        };
        let (sender, receiver) = watch::channel(());
        list.push(receiver);
        Some(Self {
            page,
            arrived: Some(sender),
        })
    }
}

impl Drop for ImportantFile {
    fn drop(&mut self) {
        self.arrived = None;
        let mut pages = PAGES.lock();
        if let Some(files) = pages.get_mut(&self.page) {
            files.stylesheets.retain(|file| file.has_changed().is_ok());
            files.scripts.retain(|file| file.has_changed().is_ok());
            if files.stylesheets.is_empty() && files.scripts.is_empty() {
                pages.remove(&self.page);
            }
        }
    }
}

/// Call this before an image is fetched from the network.
pub(crate) async fn wait_for_more_important_files(request: &Request) {
    if request.destination != Destination::Image {
        return;
    }
    let (stylesheets, scripts) = {
        let pages = PAGES.lock();
        let Some(page) = request.pipeline_id.and_then(|page| pages.get(&page)) else {
            return;
        };
        if page.first_images.contains(&request.id) {
            return;
        }
        (page.stylesheets.clone(), page.scripts.clone())
    };
    let all_arrived = |files: Vec<watch::Receiver<()>>| {
        join_all(files.into_iter().map(|mut file| async move {
            // Nothing is ever sent, so this returns once the sender is gone.
            let _ = file.changed().await;
        }))
    };
    let _ = tokio::join!(
        timeout(LIMIT_FOR_STYLESHEETS, all_arrived(stylesheets)),
        timeout(LIMIT_FOR_SCRIPTS, all_arrived(scripts)),
    );
}
