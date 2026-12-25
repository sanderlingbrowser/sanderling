//! `chrome.offscreen`: a page of an extension that nobody sees, for what its service worker cannot
//! do. As in Chrome it has a view of its own, so to its scripts it is the top one, and it stays
//! open while the service worker sleeps.

use serde_json::{Value, json};
use servo::{LoadStatus, StringRequest, WebView, WebViewBuilder, WebViewId};
use url::Url;

use super::{Extensions, Installed};

pub struct Offscreen {
    webview: WebView,
    url: Url,
    /// The script that has asked for the page, until it has loaded.
    request: Option<StringRequest>,
}

impl Installed {
    /// Carries out `chrome.offscreen.{name}`.
    pub(super) fn call_offscreen(
        &self,
        extensions: &Extensions,
        name: &str,
        details: &Value,
        request: StringRequest,
    ) {
        if !self.extension.has_permission("offscreen") {
            return request.failure("The extension does not have the permission for this.".into());
        }
        match name {
            "createDocument" => {
                if self.offscreen.borrow().is_some() {
                    return request
                        .failure("Only a single offscreen document may be created.".into());
                }
                let url = details["url"].as_str().unwrap_or_default();
                let url = self.extension.url("").and_then(|base| base.join(url).ok());
                let Some(url) = url.filter(|url| self.extension.owns(url)) else {
                    return request.failure("Invalid URL.".into());
                };
                let Some(webview) = extensions.open_hidden(url.clone()) else {
                    return request.failure("The browser is closing.".into());
                };
                *self.offscreen.borrow_mut() = Some(Offscreen {
                    webview,
                    url,
                    request: Some(request),
                });
            }
            "closeDocument" => {
                if !self.close_offscreen(extensions) {
                    return request.failure("No current offscreen document.".into());
                }
                request.success("{}".into());
            }
            // For `runtime.getContexts` too.
            _ => {
                let url = self
                    .offscreen
                    .borrow()
                    .as_ref()
                    .map(|page| page.url.to_string());
                request.success(json!({ "value": url }).to_string());
            }
        }
    }

    /// Returns whether there was such a page.
    pub(super) fn close_offscreen(&self, extensions: &Extensions) -> bool {
        let Some(page) = self.offscreen.take() else {
            return false;
        };
        extensions.rules.page_closed(page.webview.id());
        self.session.borrow_mut().webview_closed(page.webview.id());
        if let Some(request) = page.request {
            request.failure("The offscreen document was closed.".into());
        }
        true
    }

    pub(super) fn offscreen_load_status(&self, webview: WebViewId, status: LoadStatus) {
        if let Some(page) = &mut *self.offscreen.borrow_mut()
            && page.webview.id() == webview
            && matches!(status, LoadStatus::Complete | LoadStatus::Stopped)
            && let Some(request) = page.request.take()
        {
            request.success("{}".into());
        }
    }
}

impl Extensions {
    /// Opens a page of an extension that the user does not see.
    pub(super) fn open_hidden(&self, url: Url) -> Option<WebView> {
        let environment = self.environment()?;
        let webview =
            WebViewBuilder::new(&environment.servo, environment.rendering_context.clone())
                .user_content_manager(environment.content.clone())
                .delegate(environment.delegate.clone())
                .url(url)
                .build();
        webview.hide();
        self.rules.set_background(webview.id());
        Some(webview)
    }
}
