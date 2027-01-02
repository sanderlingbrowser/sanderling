/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Hands what the engine cannot show, or what a site wants saved, to the embedder. The bytes go
//! there as they arrive, so that nothing is requested twice or kept in memory. The page is told
//! that there is no content, which leaves it as it was.

use std::pin::pin;
use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use headers::{ContentType, HeaderMapExt};
use http::StatusCode;
use http::header::{CONTENT_DISPOSITION, CONTENT_ENCODING, CONTENT_LENGTH, HeaderMap};
use mime::Mime;
use net_traits::blob_url_store::parse_blob_url;
use net_traits::filemanager_thread::FileTokenCheck;
use net_traits::mime_classifier::{ApacheBugFlag, MediaType, MimeClassifier, NoSniffFlag};
use net_traits::request::{Destination, Initiator, Request};
use net_traits::response::{Response, ResponseBody};
use net_traits::{FetchTaskTarget, LoadContext, ResourceFetchTiming};
use servo_base::id::WebViewId;
use servo_url::ServoUrl;
use tokio::time::timeout;

use crate::fetch::methods::{Data, DoneChannel, FetchContext, Target, fetch};

/// How often a download that gets nothing looks whether it is still wanted.
const LOOK: Duration = Duration::from_millis(500);

/// Something to save.
pub struct Download {
    pub url: ServoUrl,
    pub webview: Option<WebViewId>,
    /// Whether it took the place of a page in a frame, which can happen without the user.
    pub is_in_frame: bool,
    /// What the link says that the file is called.
    pub name: Option<String>,
    /// The `Content-Disposition` header, which can have a name too.
    pub disposition: Option<Vec<u8>>,
    pub mime_type: Option<String>,
    /// How many bytes there will be, if the server says so.
    pub length: Option<u64>,
}

/// Where a download goes.
pub trait Sink: Send {
    /// Returns false when no more is wanted.
    fn write(&mut self, bytes: &[u8]) -> bool;
    fn is_wanted(&self) -> bool;
    /// Everything has arrived, or something went wrong.
    fn finish(self: Box<Self>, result: Result<(), String>);
}

pub trait DownloadHandler: Send + Sync {
    /// Called on the network's threads. None refuses the download.
    fn start(&self, download: Download) -> Option<Box<dyn Sink>>;
}

static HANDLER: RwLock<Option<Arc<dyn DownloadHandler>>> = RwLock::new(None);

/// The handler is for the whole process. Without one, nothing is downloaded.
pub fn set_download_handler(handler: Option<Arc<dyn DownloadHandler>>) {
    *HANDLER.write().unwrap_or_else(PoisonError::into_inner) = handler;
}

/// The handler, if this response is to be saved and not shown.
pub(crate) fn handler(request: &Request, response: &Response) -> Option<Arc<dyn DownloadHandler>> {
    let is_link = request.initiator == Initiator::Download;
    let is_page = matches!(
        request.destination,
        Destination::Document | Destination::Frame | Destination::IFrame
    );
    let response = response.actual_response();
    if !(is_link || is_page) || response.is_network_error() || !response.status.is_success() {
        return None;
    }
    let is_no_content = response.status.in_range(204..=205);
    let is_from_site = matches!(request.current_url().scheme(), "http" | "https" | "blob");
    if !is_link && (is_no_content || !is_from_site || can_show(&response.headers)) {
        return None;
    }
    HANDLER
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Whether the engine has a way to show this as a page.
fn can_show(headers: &HeaderMap) -> bool {
    let is_attachment = headers.get(CONTENT_DISPOSITION).is_some_and(|value| {
        let kind = value.as_bytes().split(|byte| *byte == b';').next();
        let kind = kind.unwrap_or_default().trim_ascii();
        // Anything that is not known counts as an attachment.
        !kind.is_empty() && !kind.eq_ignore_ascii_case(b"inline") && !kind.contains(&b'=')
    });
    if is_attachment {
        return false;
    }
    let supplied: Option<Mime> = headers.typed_get::<ContentType>().map(Into::into);
    if supplied.is_none() {
        // The page looks at the content itself.
        return true;
    }
    let mime_type = MimeClassifier::default().classify(
        LoadContext::Browsing,
        NoSniffFlag::Off,
        ApacheBugFlag::from_content_type(supplied.as_ref()),
        &supplied,
        &[],
    );
    // See servo-script/dom/pdf.
    if mime_type.essence_str() == "application/pdf" {
        return true;
    }
    !matches!(
        MimeClassifier::get_media_type(&mime_type),
        None | Some(MediaType::Font)
    )
}

/// Tells the page that there is nothing to see, and gives the rest to the handler.
pub(crate) async fn run(
    handler: Arc<dyn DownloadHandler>,
    request: &Request,
    response: Response,
    target: Target<'_>,
    done_chan: &mut DoneChannel,
    context: &FetchContext,
) -> Response {
    // The page closes the load, which must not end the download.
    context.cancellation_listener.detach();
    // The cache has this response too, and is not to keep it.
    response.aborted.store(true, Ordering::Release);

    let mut empty = Response::new(
        request.current_url(),
        ResourceFetchTiming::new(request.timing_type()),
    );
    empty.status = StatusCode::NO_CONTENT.into();
    target.process_response(request, &empty);
    target.process_response_eof(request, &empty);

    let actual = response.actual_response();
    actual.aborted.store(true, Ordering::Release);
    let header = |name| {
        actual
            .headers
            .get(name)
            .map(|value| value.as_bytes().to_vec())
    };
    let length = header(CONTENT_LENGTH)
        .filter(|_| !actual.headers.contains_key(CONTENT_ENCODING))
        .and_then(|length| String::from_utf8(length).ok()?.trim().parse().ok());
    let url = request.current_url();
    let name = (request.initiator == Initiator::Download)
        .then(|| request.url())
        .and_then(|url| {
            // See `download` in htmlhyperlinkelementutils.rs.
            let name = percent_encoding::percent_decode_str(url.fragment()?);
            Some(name.decode_utf8_lossy().into_owned())
        });
    let sink = handler.start(Download {
        url,
        webview: request.target_webview_id,
        is_in_frame: matches!(
            request.destination,
            Destination::Frame | Destination::IFrame
        ),
        name,
        disposition: header(CONTENT_DISPOSITION),
        mime_type: actual
            .headers
            .typed_get::<ContentType>()
            .map(|content_type| Mime::from(content_type).essence_str().to_owned()),
        length,
    });
    let Some(mut sink) = sink else {
        context.cancellation_listener.cancel_detached();
        return empty;
    };

    let Some((_, receiver)) = done_chan else {
        // Such as the content of a `data:` address.
        let is_written = match *actual.body.lock() {
            ResponseBody::Done(ref bytes) => sink.write(bytes),
            _ => true,
        };
        if is_written {
            sink.finish(Ok(()));
        }
        return empty;
    };
    let mut received = 0;
    let result = loop {
        let data = match timeout(LOOK, receiver.recv()).await {
            Err(_) if sink.is_wanted() => continue,
            Err(_) => break None,
            Ok(data) => data,
        };
        match data {
            Some(Data::ContentLength(_)) => {},
            Some(Data::Payload(bytes)) => {
                received += bytes.len() as u64;
                if !sink.write(&bytes) {
                    break None;
                }
            },
            Some(Data::Done) => {
                let is_complete = length.is_none_or(|length| length == received);
                break Some(is_complete.then_some(()).ok_or("The connection broke off"));
            },
            Some(Data::Error(_)) | Some(Data::Cancelled) | None => {
                break Some(Err("The connection broke off"));
            },
        }
    };
    match result {
        Some(result) => sink.finish(result.map_err(str::to_owned)),
        None => context.cancellation_listener.cancel_detached(),
    }
    empty
}

/// Saves what an address has, without a page that waits for it. `target` gets the content, until
/// `is_wanted` says no.
pub async fn save(
    request: Request,
    target: Target<'_>,
    context: &FetchContext,
    is_wanted: impl Fn() -> bool,
) {
    let mut context = context.clone();
    // Of its own, because the page that asked for this can close. The content is not kept in memory.
    context.cancellation_listener = Default::default();
    context.cancellation_listener.detach();
    // Its page can take the address back right away.
    let file = parse_blob_url(&request.current_url()).ok();
    let is_blob = request.current_url().scheme() == "blob";
    context.file_token = match file {
        Some(id) if is_blob => context.filemanager.get_token_for_file(&id, false),
        _ if is_blob => FileTokenCheck::ShouldFail,
        _ => FileTokenCheck::NotRequired,
    };
    {
        let mut fetching = pin!(fetch(request, target, &context));
        while timeout(LOOK, &mut fetching).await.is_err() {
            if !is_wanted() {
                break;
            }
        }
    }
    // Something can still arrive if it was refused or is not wanted any more.
    context.cancellation_listener.cancel_detached();
    if let Some(id) = file {
        context
            .filemanager
            .invalidate_token(&context.file_token, &id);
    }
}
