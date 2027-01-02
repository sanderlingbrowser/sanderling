/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: view transitions between two pages of a site. The new page has arrived when
//! the old one is painted into pictures. Its messages wait for that, and the pictures wait for its
//! first rendering.
//!
//! <https://drafts.csswg.org/css-view-transitions-2/#cross-document-view-transitions>

use std::time::Duration;

use js::context::JSContext;
use layout_api::QueryMsg;
use net_traits::{FetchResponseMsg, Metadata};
use paint_api::ImageUpdate;
use servo_base::id::{PipelineId, WebViewId};
use servo_constellation_traits::LoadOrigin;
use servo_constellation_traits::navigation_entries::NavigationKind;
use stylo_atoms::atom;

use crate::dom::bindings::codegen::Bindings::DocumentBinding::DocumentMethods;
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::bindings::root::DomRoot;
use crate::dom::bindings::str::DOMString;
use crate::dom::document::Document;
use crate::dom::viewtransition::{PageBefore, ViewTransition};
use crate::messaging::MainThreadScriptMsg;
use crate::event_loop::script_thread::{ScriptThread, with_script_thread};

/// For this long the pictures of the page before are kept for a page that shows nothing yet.
const LONGEST_WAIT_FOR_PAGE: Duration = Duration::from_secs(4);

/// A page that has arrived, but waits.
pub(crate) struct WaitingPage {
    pub(crate) pipeline_id: PipelineId,
    webview_id: WebViewId,
    old_page: PipelineId,
    pub(crate) messages: Vec<FetchResponseMsg>,
    may_go_on: bool,
}

impl ScriptThread {
    /// <https://html.spec.whatwg.org/multipage/#deactivate-a-document-for-a-cross-document-navigation>
    ///
    /// Gives the message back if the new page need not wait.
    pub(crate) fn leave_page_for(
        &self,
        cx: &mut JSContext,
        new_page: PipelineId,
        message: FetchResponseMsg,
    ) -> Option<FetchResponseMsg> {
        let FetchResponseMsg::ProcessResponse(_, Ok(metadata)) = &message else {
            return Some(message);
        };
        let Some((old_page, kind, may_have_transition)) =
            self.page_left_for(new_page, metadata.metadata())
        else {
            return Some(message);
        };
        let types = may_have_transition
            .then(|| old_page.window().layout().query_transition_between_pages())
            .flatten();
        let wants_event = old_page.wants_event(&atom!("pageswap"));
        if types.is_none() && !wants_event {
            return Some(message);
        }
        let url = metadata.metadata().final_url.clone();
        let activation = wants_event
            .then(|| {
                let navigation = old_page.window().Navigation(cx);
                navigation.activation_of_next_page(cx, &url, new_page, kind)
            })
            .flatten();
        let Some(types) = types else {
            old_page.tell_of_next_page(cx, activation.as_deref(), None);
            return Some(message);
        };
        self.waiting_pages.borrow_mut().push(WaitingPage {
            pipeline_id: new_page,
            webview_id: old_page.webview_id(),
            old_page: old_page.window().pipeline_id(),
            messages: vec![message],
            may_go_on: false,
        });
        let types = types.iter().map(|name| DOMString::from(&**name)).collect();
        let transition = ViewTransition::leave(cx, &old_page, types, new_page);
        old_page.tell_of_next_page(cx, activation.as_deref(), Some(&transition));
        None
    }

    /// The page that is shown where the new one will be, if both belong to one site and the old one
    /// has not heard of the new one. Also how it gets there, and whether there may be a transition.
    fn page_left_for(
        &self,
        new_page: PipelineId,
        metadata: &Metadata,
    ) -> Option<(DomRoot<Document>, NavigationKind, bool)> {
        let loads = self.incomplete_loads.borrow();
        let load = loads.iter().find(|load| load.pipeline_id == new_page)?;
        let is_download = metadata
            .headers
            .as_ref()
            .and_then(|headers| headers.get("content-disposition"))
            .is_some_and(|value| {
                let value = value.as_bytes().trim_ascii_start();
                value.len() >= 10 && value[..10].eq_ignore_ascii_case(b"attachment")
            });
        if is_download || metadata.status.in_range(204..=205) {
            return None;
        }
        let old_page = self
            .documents
            .borrow()
            .iter()
            .map(|(_, document)| document)
            .find(|document| {
                document.is_fully_active() &&
                    document
                        .browsing_context()
                        .is_some_and(|proxy| proxy.browsing_context_id() == load.browsing_context_id)
            })?;
        if old_page.has_told_of_next_page() || old_page.is_initial_about_blank() {
            return None;
        }
        let origin = old_page.origin().immutable().clone();
        let is_same_site = metadata.final_url.origin() == origin &&
            load.load_data.url.origin() == origin &&
            load.url_list.iter().all(|url| url.origin() == origin);
        if !is_same_site {
            return None;
        }
        let data = &load.load_data;
        let kind = if data.history_navigation {
            NavigationKind::Traverse
        } else if data.reload_navigation {
            NavigationKind::Reload
        } else if data.replaces_entry {
            NavigationKind::Replace
        } else {
            NavigationKind::Push
        };
        // <https://drafts.csswg.org/css-view-transitions-2/#can-navigation-trigger-a-cross-document-view-transition>
        let may_have_transition = !old_page.Hidden() &&
            old_page.has_been_revealed() &&
            match kind {
                NavigationKind::Traverse => true,
                NavigationKind::Reload => false,
                _ => !matches!(data.load_origin, LoadOrigin::Constellation),
            };
        Some((old_page, kind, may_have_transition))
    }

    /// The page before is painted into pictures, or there is no transition.
    pub(crate) fn let_navigation_go_on(new_page: PipelineId, before: Option<PageBefore>) {
        with_script_thread(|script_thread| {
            let mut pages = script_thread.waiting_pages.borrow_mut();
            let Some(page) = pages.iter_mut().find(|page| page.pipeline_id == new_page) else {
                return;
            };
            page.may_go_on = true;
            if let Some(before) = before {
                script_thread.pages_before.borrow_mut().push((new_page, before));
            }
            // Scripts may be running.
            let _ = script_thread
                .senders
                .self_sender
                .send(MainThreadScriptMsg::ShowWaitingPages);
        })
    }

    pub(crate) fn show_waiting_pages(&self, cx: &mut JSContext) {
        loop {
            let page = {
                let mut pages = self.waiting_pages.borrow_mut();
                let Some(index) = pages.iter().position(|page| page.may_go_on) else {
                    return;
                };
                pages.remove(index)
            };
            for (index, message) in page.messages.into_iter().enumerate() {
                self.handle_page_response(cx, page.pipeline_id, message);
                // Nothing comes of some responses. Then the old page stays.
                if index == 0 && self.documents.borrow().find_document(page.pipeline_id).is_none() {
                    self.drop_page_before(page.pipeline_id, page.webview_id);
                    self.stay_on_page(cx, page.old_page);
                }
            }
        }
    }

    fn stay_on_page(&self, cx: &mut JSContext, page: PipelineId) {
        let document = self.documents.borrow().find_document(page);
        if let Some(document) = document {
            document.note_that_it_stays();
            if let Some(transition) = document.active_view_transition() {
                transition.skip_leaving(cx);
            }
        }
    }

    /// The new page is closed.
    pub(crate) fn forget_transition_to(
        &self,
        cx: &mut JSContext,
        webview_id: WebViewId,
        new_page: PipelineId,
    ) {
        let waiting = {
            let mut pages = self.waiting_pages.borrow_mut();
            let index = pages.iter().position(|page| page.pipeline_id == new_page);
            index.map(|index| pages.remove(index))
        };
        self.drop_page_before(new_page, webview_id);
        if let Some(page) = waiting {
            self.stay_on_page(cx, page.old_page);
        }
    }

    fn take_page_before(&self, new_page: PipelineId) -> Option<PageBefore> {
        let mut pages = self.pages_before.borrow_mut();
        let index = pages.iter().position(|(page, _)| *page == new_page)?;
        Some(pages.remove(index).1)
    }

    pub(crate) fn drop_page_before(&self, new_page: PipelineId, webview_id: WebViewId) {
        if let Some(before) = self.take_page_before(new_page) {
            self.delete_pictures(webview_id, before);
        }
    }

    fn delete_pictures(&self, webview_id: WebViewId, before: PageBefore) {
        let updates: Vec<_> = before.pictures().map(ImageUpdate::DeleteSnapshot).collect();
        self.paint_api.update_images(webview_id.into(), updates.into());
    }

    /// Whether the page has to be told that it is shown before it is painted, and can't be yet.
    pub(crate) fn waits_to_be_revealed(&self, document: &Document) -> bool {
        !document.has_been_revealed() &&
            (document.wants_event(&atom!("pagereveal")) ||
                self.pages_before
                    .borrow()
                    .iter()
                    .any(|(page, _)| *page == document.window().pipeline_id()))
    }

    /// <https://html.spec.whatwg.org/multipage/#reveal>
    ///
    /// Gives `false` if the page may not be painted yet.
    pub(crate) fn reveal(&self, cx: &mut JSContext, document: &Document) -> bool {
        if document.is_initial_about_blank() {
            return true;
        }
        if !document.can_be_revealed() {
            return !self.waits_to_be_revealed(document);
        }
        let Some(before) = self.take_page_before(document.window().pipeline_id()) else {
            document.reveal(cx, None);
            self.perform_a_microtask_checkpoint(cx);
            return !document.is_render_blocked();
        };
        let window = document.window();
        let can_go_on = !document.Hidden() &&
            before.left_at.elapsed() < LONGEST_WAIT_FOR_PAGE &&
            before.origin == *document.origin().immutable();
        let types = can_go_on
            .then(|| {
                window.layout_reflow(cx, QueryMsg::FlushForUpdateTheRenderingQuery);
                window.layout().query_transition_between_pages()
            })
            .flatten();
        let Some(types) = types else {
            self.delete_pictures(document.webview_id(), before);
            document.reveal(cx, None);
            self.perform_a_microtask_checkpoint(cx);
            return !document.is_render_blocked();
        };
        let types = types.iter().map(|name| DOMString::from(&**name)).collect();
        let transition = ViewTransition::arrive(cx, document, types, before);
        document.reveal(cx, Some(&transition));
        self.perform_a_microtask_checkpoint(cx);
        transition.show_arrival(cx);
        !document.is_render_blocked()
    }
}
