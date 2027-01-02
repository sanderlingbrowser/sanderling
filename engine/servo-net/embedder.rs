/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::path::PathBuf;

use cookie::Cookie;
use embedder_traits::{
    AuthenticationResponse, EmbedderControlId, FilePickerRequest, WebResourceRequest,
    WebResourceResponseMsg,
};
use net_traits::CookieOperationId;
use servo_base::id::WebViewId;
use servo_url::ServoUrl;
use servo_url::outside::OutsideLink;
use tokio::sync::mpsc::UnboundedSender as TokioSender;
use tokio::sync::oneshot::Sender as TokioOneshotSender;

/// Messages sent from the network threads to the embedder.
pub enum NetToEmbedderMsg {
    /// Open file dialog to select files. Set boolean flag to true allows to select multiple files.
    SelectFiles(
        EmbedderControlId,
        FilePickerRequest,
        TokioOneshotSender<Option<Vec<PathBuf>>>,
    ),
    WebResourceRequested(
        Option<WebViewId>,
        WebResourceRequest,
        TokioSender<WebResourceResponseMsg>,
    ),
    /// Request authentication for a load or navigation from the embedder.
    RequestAuthentication(
        WebViewId,
        ServoUrl,
        bool, /* for proxy */
        TokioOneshotSender<Option<AuthenticationResponse>>,
    ),
    /// Response to an asynchronous request from SiteDataManager with cookies result.
    EmbedderCookieOperationResponseWithCookies(CookieOperationId, Vec<Cookie<'static>>),
    /// Response to an asynchronous request from SiteDataManager.
    EmbedderCookieOperationResponse(CookieOperationId),
    /// Sanderling: a response asked, via `Clear-Site-Data: "storage"`, to clear the storage
    /// (localStorage, sessionStorage, IndexedDB, Cache Storage) of its own origin. The URL is the
    /// net-authenticated response URL, so the embedder derives the origin from it and the page can
    /// never name another origin's data. Scoped per origin, so a sibling subdomain is untouched.
    /// The bool is whether the response belongs to a private (incognito) window, so only that
    /// window's store is cleared and a private sign-out never wipes normal-window data.
    /// The sender says that the storage is gone: the response waits for that, so that its page
    /// never finds what it asked to clear.
    ClearStorageForOrigin(ServoUrl, bool, TokioOneshotSender<()>),
    /// Sanderling: a response asked, via `Clear-Site-Data` with `"cache"` or `"storage"`, to keep no compiled
    /// scripts of its site. Not sent for private windows, which keep none.
    ForgetCompiledScripts(ServoUrl),
    /// Sanderling: the address of a page has led to one that is for another app, or a frame is to
    /// go to one. What was there before stays.
    OutsideLink(WebViewId, OutsideLink),
}
