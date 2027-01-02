/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::path::PathBuf;

use embedder_traits::{ClipboardContents, ClipboardFiles, ClipboardWriteResult};
use image::RgbaImage;
use servo_base::generic_channel::GenericCallback;

use crate::WebView;

pub struct StringRequest {
    pub(crate) result_sender: GenericCallback<Result<String, String>>,
    response_sent: bool,
}

impl StringRequest {
    pub fn success(mut self, string: String) {
        let _ = self.result_sender.send(Ok(string));
        self.response_sent = true;
    }

    pub fn failure(mut self, message: String) {
        let _ = self.result_sender.send(Err(message));
        self.response_sent = true;
    }
}

impl From<GenericCallback<Result<String, String>>> for StringRequest {
    fn from(result_sender: GenericCallback<Result<String, String>>) -> Self {
        Self {
            result_sender,
            response_sent: false,
        }
    }
}

impl Drop for StringRequest {
    fn drop(&mut self) {
        if !self.response_sent {
            let _ = self
                .result_sender
                .send(Err("No response sent to request.".into()));
        }
    }
}

/// Sanderling: A question for the picture or the files in the system clipboard, which the user has
/// just pasted into a page. Without an answer, there are none.
pub struct ClipboardFilesRequest {
    webview: WebView,
    result_sender: Option<GenericCallback<ClipboardFiles>>,
}

impl ClipboardFilesRequest {
    pub(crate) fn new(webview: WebView, result_sender: GenericCallback<ClipboardFiles>) -> Self {
        Self {
            webview,
            result_sender: Some(result_sender),
        }
    }

    /// The page can read these files from now on. Folders are left out.
    pub fn files(mut self, mut files: Vec<PathBuf>) {
        files.retain(|file| file.is_file());
        if !files.is_empty() {
            self.webview.set_pasted_files(files);
            self.send(ClipboardFiles::Files);
        }
    }

    pub fn picture(mut self, mut picture: RgbaImage) {
        // Some programs on Windows leave the part for transparency empty.
        if picture.pixels().all(|pixel| pixel[3] == 0) {
            picture.pixels_mut().for_each(|pixel| pixel[3] = 255);
        }
        let Some(result_sender) = self.result_sender.take() else {
            return;
        };
        // This takes a moment for a picture of the whole screen.
        std::thread::spawn(move || {
            let _ = result_sender.send(match png(&picture) {
                Some(png) => ClipboardFiles::Picture(png),
                None => ClipboardFiles::None,
            });
        });
    }

    fn send(&mut self, files: ClipboardFiles) {
        if let Some(result_sender) = self.result_sender.take() {
            let _ = result_sender.send(files);
        }
    }
}

impl Drop for ClipboardFilesRequest {
    fn drop(&mut self) {
        self.send(ClipboardFiles::None);
    }
}

/// Sanderling: What a page writes to the system clipboard. Unless [`Self::done`] is called, the page
/// is told that it did not work.
pub struct ClipboardWriteRequest {
    contents: ClipboardContents,
    result_sender: Option<GenericCallback<ClipboardWriteResult>>,
}

impl ClipboardWriteRequest {
    pub(crate) fn new(
        contents: ClipboardContents,
        result_sender: GenericCallback<ClipboardWriteResult>,
    ) -> Self {
        Self {
            contents,
            result_sender: Some(result_sender),
        }
    }

    pub fn text(&self) -> Option<&str> {
        self.contents.text.as_deref()
    }

    pub fn html(&self) -> Option<&str> {
        self.contents.html.as_deref()
    }

    /// The picture. This copies it.
    pub fn picture(&self) -> Option<RgbaImage> {
        let picture = self.contents.picture.as_ref()?;
        RgbaImage::from_raw(picture.width, picture.height, picture.pixels.to_vec())
    }

    /// All of it is in the clipboard now.
    pub fn done(mut self) {
        self.answer(ClipboardWriteResult::Written);
    }

    fn answer(&mut self, result: ClipboardWriteResult) {
        if let Some(result_sender) = self.result_sender.take() {
            let _ = result_sender.send(result);
        }
    }
}

impl Drop for ClipboardWriteRequest {
    fn drop(&mut self) {
        self.answer(ClipboardWriteResult::Failed);
    }
}

fn png(picture: &RgbaImage) -> Option<Vec<u8>> {
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    let mut png = Vec::new();
    let encoder =
        PngEncoder::new_with_quality(&mut png, CompressionType::Fast, FilterType::Adaptive);
    picture.write_with_encoder(encoder).ok()?;
    Some(png)
}

/// A delegate that is responsible for accessing the system clipboard. On Mac, Windows, and
/// Linux if the `clipboard` feature is enabled, a default delegate is automatically used
/// that implements clipboard support. An embedding application can override this delegate
/// by using this trait.
pub trait ClipboardDelegate {
    /// A request to clear all contents of the system clipboard.
    fn clear(&self, _webview: WebView) {}

    /// A request to get the text contents of the system clipboard. Once the contents are
    /// retrieved the embedder should call [`StringRequest::success`] with the text or
    /// [`StringRequest::failure`] with a failure message.
    fn get_text(&self, _webview: WebView, _request: StringRequest) {}

    /// Sanderling: A request to get the picture or the files in the system clipboard.
    fn get_files(&self, _webview: WebView, _request: ClipboardFilesRequest) {}

    /// Sanderling: A request to get the HTML in the system clipboard, as another program wrote it.
    /// Without an answer, there is none.
    fn get_html(&self, _webview: WebView, _request: StringRequest) {}

    /// A request to set the text contents of the system clipboard to `new_contents`.
    fn set_text(&self, _webview: WebView, _new_contents: String) {}

    /// Sanderling: A request to put text, HTML or a picture into the system clipboard, in place of
    /// all that is there. Without an own answer, only the text is taken.
    fn set_contents(&self, webview: WebView, request: ClipboardWriteRequest) {
        if let Some(text) = request.text() {
            self.set_text(webview, text.to_owned());
            request.done();
        }
    }
}

pub(crate) struct DefaultClipboardDelegate;

impl ClipboardDelegate for DefaultClipboardDelegate {
    fn clear(&self, _webview: WebView) {
        clipboard::clear();
    }

    fn get_text(&self, _webview: WebView, request: StringRequest) {
        clipboard::get_text(request);
    }

    fn get_files(&self, _webview: WebView, request: ClipboardFilesRequest) {
        clipboard::get_files(request);
    }

    fn get_html(&self, _webview: WebView, request: StringRequest) {
        clipboard::get_html(request);
    }

    fn set_text(&self, _webview: WebView, new_contents: String) {
        clipboard::set_text(new_contents);
    }

    fn set_contents(&self, _webview: WebView, request: ClipboardWriteRequest) {
        clipboard::set_contents(request);
    }
}

mod fallback_clipboard {
    use std::sync::{LockResult, Mutex, OnceLock};

    use crate::clipboard_delegate::StringRequest;

    /// If the clipboard cannot be accessed, we fall back to a simple `String` to store
    /// text for the clipboard. This obviously does not work across processes.
    static SHARED_FALLBACK_CLIPBOARD: OnceLock<Mutex<String>> = OnceLock::new();

    fn with_shared_clipboard(callback: impl FnOnce(&mut String)) {
        let clipboard_mutex =
            SHARED_FALLBACK_CLIPBOARD.get_or_init(|| Mutex::new(Default::default()));
        if let LockResult::Ok(mut string) = clipboard_mutex.lock() {
            callback(&mut string)
        }
    }

    pub(super) fn clear() {
        with_shared_clipboard(|clipboard_string| {
            clipboard_string.clear();
        });
    }

    pub(super) fn get_text(request: StringRequest) {
        with_shared_clipboard(move |clipboard_string| request.success(clipboard_string.clone()));
    }

    pub(super) fn set_text(new_contents: String) {
        with_shared_clipboard(move |clipboard_string| {
            *clipboard_string = new_contents;
        });
    }
}

#[cfg(all(
    feature = "clipboard",
    not(any(target_os = "android", target_env = "ohos"))
))]
mod clipboard {
    use std::sync::OnceLock;

    use arboard::{Clipboard, ImageData};
    use embedder_traits::ClipboardContents;
    use image::RgbaImage;
    use parking_lot::Mutex;

    use super::{ClipboardFilesRequest, ClipboardWriteRequest, StringRequest};
    use crate::clipboard_delegate::fallback_clipboard;

    /// A shared clipboard for use by the [`DefaultClipboardDelegate`](super::DefaultClipboardDelegate).
    /// This is protected by a mutex so that it can only be used by one thread at a time.
    /// The `arboard` documentation suggests that more than one thread shouldn't try to access
    /// the Windows clipboard at a time. See <https://docs.rs/arboard/latest/arboard/struct.Clipboard.html>.
    static SHARED_CLIPBOARD: OnceLock<Option<Mutex<Clipboard>>> = OnceLock::new();

    fn with_shared_clipboard<ResultType>(
        callback: impl FnOnce(&mut Clipboard) -> Result<ResultType, arboard::Error>,
    ) -> Result<ResultType, arboard::Error> {
        match SHARED_CLIPBOARD.get_or_init(|| Clipboard::new().ok().map(Mutex::new)) {
            Some(clipboard_mutex) => callback(&mut clipboard_mutex.lock()),
            None => Err(arboard::Error::ClipboardNotSupported),
        }
    }

    pub(super) fn clear() {
        if with_shared_clipboard(|clipboard| clipboard.clear()).is_err() {
            fallback_clipboard::clear();
        }
    }

    pub(super) fn get_text(request: StringRequest) {
        if let Ok(text) = with_shared_clipboard(|clipboard| clipboard.get_text()) {
            request.success(text);
            return;
        };
        fallback_clipboard::get_text(request);
    }

    pub(super) fn get_files(request: ClipboardFilesRequest) {
        // A file manager may also give the icon of a file as a picture.
        if let Ok(files) = with_shared_clipboard(|clipboard| clipboard.get().file_list()) &&
            !files.is_empty()
        {
            request.files(files);
        } else if let Ok(picture) = with_shared_clipboard(|clipboard| clipboard.get_image()) &&
            let Some(picture) = RgbaImage::from_raw(
                picture.width as u32,
                picture.height as u32,
                picture.bytes.into_owned(),
            )
        {
            request.picture(picture);
        }
    }

    pub(super) fn get_html(request: StringRequest) {
        if let Ok(html) = with_shared_clipboard(|clipboard| clipboard.get().html()) &&
            html.len() <= ClipboardContents::MOST_TEXT
        {
            request.success(html);
        }
    }

    pub(super) fn set_text(new_contents: String) {
        if with_shared_clipboard(|clipboard| clipboard.set_text(&new_contents)).is_err() {
            fallback_clipboard::set_text(new_contents);
        }
    }

    pub(super) fn set_contents(request: ClipboardWriteRequest) {
        let has_picture = request.contents.picture.is_some();
        let write = move || {
            let result = if let Some(picture) = request.picture() {
                let (width, height) = picture.dimensions();
                let picture = ImageData {
                    width: width as usize,
                    height: height as usize,
                    bytes: picture.into_raw().into(),
                };
                with_shared_clipboard(|clipboard| clipboard.set_image(picture))
            } else if let Some(html) = request.html() {
                with_shared_clipboard(|clipboard| clipboard.set_html(html, request.text()))
            } else if let Some(text) = request.text() {
                with_shared_clipboard(|clipboard| clipboard.set_text(text))
            } else {
                return;
            };
            match result {
                Ok(()) => request.done(),
                Err(error) => {
                    log::warn!("Could not write to the clipboard: {error}");
                    // The program itself can still paste it.
                    if let Some(text) = request.text() {
                        fallback_clipboard::set_text(text.to_owned());
                    }
                },
            }
        };
        // A large picture takes a moment, because it is written as a new file. All else is there at
        // once, for a paste that comes right after.
        if has_picture {
            std::thread::spawn(write);
        } else {
            write();
        }
    }
}

#[cfg(all(feature = "clipboard", target_env = "ohos"))]
mod clipboard {
    use super::{ClipboardFilesRequest, ClipboardWriteRequest, StringRequest};
    use crate::clipboard_delegate::fallback_clipboard;

    pub(super) fn clear() {
        if let Err(error) = ohos_pasteboard::clear() {
            log::warn!(
                "OHOS pasteboard clear failed ({error}); using in-memory fallback_clipboard"
            );
            fallback_clipboard::clear();
        }
    }

    pub(super) fn get_text(request: StringRequest) {
        match ohos_pasteboard::get_text() {
            Ok(text) => request.success(text),
            Err(ohos_pasteboard::Error::NoText) => request.success(String::new()),
            Err(error) => {
                log::warn!(
                    "OHOS pasteboard get_text failed ({error}); using in-memory fallback_clipboard"
                );
                fallback_clipboard::get_text(request);
            },
        }
    }

    pub(super) fn get_files(_: ClipboardFilesRequest) {}

    pub(super) fn get_html(_: StringRequest) {}

    pub(super) fn set_text(new_contents: String) {
        if let Err(error) = ohos_pasteboard::set_text(&new_contents) {
            log::warn!(
                "OHOS pasteboard set_text failed ({error}); using in-memory fallback_clipboard"
            );
            fallback_clipboard::set_text(new_contents);
        }
    }

    pub(super) fn set_contents(request: ClipboardWriteRequest) {
        if let Some(text) = request.text() {
            set_text(text.to_owned());
            request.done();
        }
    }
}

#[cfg(any(
    not(feature = "clipboard"),
    all(feature = "clipboard", target_os = "android")
))]
mod clipboard {
    use super::{ClipboardFilesRequest, ClipboardWriteRequest, StringRequest};
    use crate::clipboard_delegate::fallback_clipboard;

    pub(super) fn clear() {
        fallback_clipboard::clear();
    }

    pub(super) fn get_text(request: StringRequest) {
        fallback_clipboard::get_text(request);
    }

    pub(super) fn get_files(_: ClipboardFilesRequest) {}

    pub(super) fn get_html(_: StringRequest) {}

    pub(super) fn set_text(new_contents: String) {
        fallback_clipboard::set_text(new_contents);
    }

    pub(super) fn set_contents(request: ClipboardWriteRequest) {
        if let Some(text) = request.text() {
            set_text(text.to_owned());
            request.done();
        }
    }
}
