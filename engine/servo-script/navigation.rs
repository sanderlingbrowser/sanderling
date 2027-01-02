/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! The listener that encapsulates all state for an in-progress document request.
//! Any redirects that are encountered are followed. Whenever a non-redirect
//! response is received, it is forwarded to the appropriate script thread.

use std::cell::Cell;
use std::rc::Rc;

use content_security_policy::sandboxing_directive::SandboxingFlagSet;
use crossbeam_channel::Sender;
use embedder_traits::{EmbedderMsg, ViewportDetails};
use embedder_traits::user_contents::UserContentManagerId;
use http::{HeaderValue, Method, header};
use js::context::JSContext;
use net_traits::blob_url_store::UrlWithBlobClaim;
use net_traits::page_redirects;
use net_traits::request::{
    CredentialsMode, Destination, InsecureRequestsPolicy, Origin, PreloadedResources, RedirectMode,
    Referrer, RequestBuilder, RequestClient, RequestMode,
};
use net_traits::response::ResponseInit;
use net_traits::{
    BoxedFetchCallback, CoreResourceMsg, CoreResourceThread, DOCUMENT_ACCEPT_HEADER_VALUE,
    FetchChannels, FetchResponseMsg, Metadata, ReferrerPolicy, fetch_async,
    set_default_accept_language,
};
use script_bindings::inheritance::Castable;
use script_traits::{DocumentActivity, NewPipelineInfo, WebViewState};
use servo_base::cross_process_instant::CrossProcessInstant;
use servo_base::generic_channel::GenericSend;
use servo_base::id::{BrowsingContextId, PipelineId, WebViewId};
use servo_constellation_traits::navigation_entries::NavigationState;
use servo_constellation_traits::{
    LeavingWindow, LoadData, LoadOrigin, NavigationHistoryBehavior, ScriptToConstellationMessage,
    TargetSnapshotParams,
};
use servo_url::origin::is_local_with_origin;
use servo_url::{ImmutableOrigin, MutableOrigin, ServoUrl};
use url::Position;

use crate::dom::bindings::codegen::Bindings::HTMLIFrameElementBinding::HTMLIFrameElementMethods;
use crate::dom::bindings::codegen::Bindings::NavigationBinding::NavigationType;
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::document::{AbortReason, Document};
use crate::dom::element::Element;
use crate::dom::history::PushOrReplace;
use crate::dom::html::htmliframeelement::HTMLIFrameElement;
use crate::dom::navigation::navigation::{NavigateSource, Outcome};
use crate::dom::node::node::NodeTraits;
use crate::dom::window::Window;
use crate::dom::windowproxy::WindowProxy;
use crate::event_loop::script_thread::ScriptThread;
use crate::messaging::MainThreadScriptMsg;
use crate::url::hold_blob_for_navigation;

#[derive(Clone)]
pub struct NavigationListener {
    request_builder: RequestBuilder,
    main_thread_sender: Sender<MainThreadScriptMsg>,
    // Whether or not results are sent to the main thread. After a redirect results are no longer sent,
    // as the main thread has already started a new request.
    send_results_to_main_thread: Cell<bool>,
}

impl NavigationListener {
    pub(crate) fn into_callback(self) -> BoxedFetchCallback {
        Box::new(move |response_msg| self.notify_fetch(response_msg))
    }

    pub fn new(
        request_builder: RequestBuilder,
        main_thread_sender: Sender<MainThreadScriptMsg>,
    ) -> NavigationListener {
        NavigationListener {
            request_builder,
            main_thread_sender,
            send_results_to_main_thread: Cell::new(true),
        }
    }

    pub fn initiate_fetch(
        self,
        core_resource_thread: &CoreResourceThread,
        response_init: Option<ResponseInit>,
    ) {
        fetch_async(
            core_resource_thread,
            self.request_builder.clone(),
            response_init,
            self.into_callback(),
        );
    }

    fn notify_fetch(&self, message: FetchResponseMsg) {
        // If we've already asked the main thread to redirect the response, then stop sending results
        // for this fetch. The main thread has already replaced it.
        if !self.send_results_to_main_thread.get() {
            return;
        }

        // If this is a redirect, don't send any more message after this one.
        if Self::http_redirect_metadata(&message).is_some() {
            self.send_results_to_main_thread.set(false);
        }

        let pipeline_id = self
            .request_builder
            .pipeline_id
            .expect("Navigation should always have an associated Pipeline");
        let result = self
            .main_thread_sender
            .send(MainThreadScriptMsg::NavigationResponse {
                pipeline_id,
                message: Box::new(message),
            });

        if let Err(error) = result {
            warn!(
                "Failed to send network message to pipeline {:?}: {error:?}",
                pipeline_id
            );
        }
    }

    pub(crate) fn http_redirect_metadata(message: &FetchResponseMsg) -> Option<&Metadata> {
        let FetchResponseMsg::ProcessResponse(_, Ok(metadata)) = message else {
            return None;
        };

        // Don't allow redirects for non HTTP(S) URLs.
        // Sanderling: a server cannot redirect to an extension, which the network code checks. But
        // the extension can do that itself.
        let metadata = metadata.metadata();
        // Sanderling: an extension can send the user to one of its pages. The network side removes
        // this header from what sites send.
        let by_extension = metadata
            .headers
            .as_ref()
            .is_some_and(|headers| headers.contains_key("x-sanderling-extension-redirect"));
        if by_extension && matches!(metadata.location_url, Some(Ok(_))) {
            return Some(metadata);
        }
        if !matches!(
            metadata.location_url,
            Some(Ok(ref location_url)) if matches!(location_url.scheme(), "http" | "https") ||
                page_redirects::changes_process(&metadata.final_url, location_url)
        ) {
            return None;
        }

        Some(metadata)
    }
}

/// A document load that is in the process of fetching the requested resource. Contains
/// data that will need to be present when the document and frame tree entry are created,
/// but is only easily available at initiation of the load and on a push basis (so some
/// data will be updated according to future resize events, viewport changes, etc.)
#[derive(JSTraceable)]
pub(crate) struct InProgressLoad {
    /// The pipeline which requested this load.
    #[no_trace]
    pub(crate) pipeline_id: PipelineId,
    /// The browsing context being loaded into.
    #[no_trace]
    pub(crate) browsing_context_id: BrowsingContextId,
    /// The shared state for the `WebView` of this [`InProgressLoad`].
    #[no_trace]
    pub(crate) webview_state: Rc<WebViewState>,
    /// The parent pipeline and frame type associated with this load, if any.
    #[no_trace]
    pub(crate) parent_info: Option<PipelineId>,
    /// The opener, if this is an auxiliary.
    #[no_trace]
    pub(crate) opener: Option<BrowsingContextId>,
    /// The current window size associated with this pipeline.
    #[no_trace]
    pub(crate) viewport_details: ViewportDetails,
    /// The activity level of the document (inactive, active or fully active).
    #[no_trace]
    pub(crate) activity: DocumentActivity,
    /// Window is throttled, running timers at a heavily limited rate.
    pub(crate) throttled: bool,
    /// Added for Sanderling: whether the tab is hidden.
    pub(crate) is_hidden: bool,
    /// Timestamp reporting the time when the browser started this load.
    #[no_trace]
    pub(crate) navigation_start: CrossProcessInstant,
    /// The [`LoadData`] associated with this load.
    #[no_trace]
    pub(crate) load_data: LoadData,
    /// A list of URL to keep track of all the redirects that have happened during
    /// this load.
    #[no_trace]
    pub(crate) url_list: Vec<UrlWithBlobClaim>,
    #[no_trace]
    /// The [`UserContentManagerId`] associated with this load's `WebView`.
    pub(crate) user_content_manager_id: Option<UserContentManagerId>,
    /// The [`TargetSnapshotParams`] to use when creating this document.
    #[no_trace]
    pub(crate) target_snapshot_params: TargetSnapshotParams,
    /// Name of this iframe, if any
    pub(crate) frame_name: Option<String>,
}

impl InProgressLoad {
    /// Create a new InProgressLoad object.
    pub(crate) fn new(
        new_pipeline_info: NewPipelineInfo,
        webview_state: Rc<WebViewState>,
    ) -> InProgressLoad {
        let url = new_pipeline_info.load_data.url.clone();

        InProgressLoad {
            pipeline_id: new_pipeline_info.new_pipeline_id,
            browsing_context_id: new_pipeline_info.browsing_context_id,
            webview_state,
            parent_info: new_pipeline_info.parent_info,
            opener: new_pipeline_info.opener,
            viewport_details: new_pipeline_info.viewport_details,
            activity: DocumentActivity::FullyActive,
            throttled: false,
            is_hidden: false,
            navigation_start: CrossProcessInstant::now(),
            load_data: new_pipeline_info.load_data,
            url_list: vec![UrlWithBlobClaim::from_url_without_having_claimed_blob(url)],
            user_content_manager_id: new_pipeline_info.user_content_manager_id,
            target_snapshot_params: new_pipeline_info.target_snapshot_params,
            frame_name: new_pipeline_info.frame_name,
        }
    }

    pub(crate) fn webview_id(&self) -> WebViewId {
        self.webview_state.id
    }

    pub(crate) fn request_builder(&mut self) -> RequestBuilder {
        page_request(
            &self.load_data,
            self.pipeline_id,
            self.webview_state.id,
            self.parent_info.is_some(),
            self.url_list.clone(),
        )
    }
}

/// Changed for Sanderling: a function of its own, because [`fetch_next_page_early`] needs the very
/// same request.
fn page_request(
    load_data: &LoadData,
    id: PipelineId,
    webview_id: WebViewId,
    is_nested: bool,
    url_list: Vec<UrlWithBlobClaim>,
) -> RequestBuilder {
    let client_origin = match load_data.load_origin {
        LoadOrigin::Script(ref initiator_origin) => initiator_origin.immutable().clone(),
        // Sanderling: tells an extension's page, or one of the browser, that the embedder opens from
        // one that a web page tries to open.
        _ if is_local_with_origin(load_data.url.scheme()) => load_data.url.origin(),
        // Sanderling: the same for files, which web pages cannot open.
        _ if load_data.url.scheme() == "file" => ImmutableOrigin::new_opaque_for_file(),
        _ => ImmutableOrigin::new_opaque(),
    };

    // Changed for Sanderling: a link, a form or a script can lead a frame somewhere, as the standard
    // says with the purpose of the frame. Servo took it for a whole tab, which may go to an address
    // that is not encrypted.
    let destination = match load_data.destination {
        Destination::Document if is_nested => Destination::IFrame,
        destination => destination,
    };

    let insecure_requests_policy = load_data
        .inherited_insecure_requests_policy
        .unwrap_or(InsecureRequestsPolicy::DoNotUpgrade);

    let request_client = RequestClient {
        preloaded_resources: PreloadedResources::default(),
        policy_container: load_data.policy_container.clone().unwrap_or_default(),
        origin: Origin::Origin(client_origin),
        is_nested_browsing_context: is_nested,
        insecure_requests_policy,
        upgrade_insecure_navigations_set: load_data
            .inherited_upgrade_insecure_navigations_set
            .clone(),
        has_trustworthy_ancestor_origin: load_data.has_trustworthy_ancestor_origin,
        network_partition_key: None,
        frame_place: load_data.parent_place.clone(),
    };

    let mut request_builder = RequestBuilder::new(
        Some(webview_id),
        UrlWithBlobClaim::from_url_without_having_claimed_blob(load_data.url.clone()),
        load_data.referrer.clone(),
    )
    .method(load_data.method.clone())
    .destination(destination)
    .mode(RequestMode::Navigate)
    .credentials_mode(CredentialsMode::Include)
    .use_url_credentials(true)
    .pipeline_id(Some(id))
    .referrer_policy(load_data.referrer_policy)
    .policy_container(load_data.policy_container.clone().unwrap_or_default())
    .headers(load_data.headers.clone())
    .body(load_data.data.clone())
    .redirect_mode(RedirectMode::Manual)
    .crash(load_data.crash.clone())
    .client(request_client)
    .user_activation(load_data.has_transient_activation)
    .url_list(url_list);

    request_builder.reload_navigation = load_data.reload_navigation;
    request_builder.history_navigation = load_data.history_navigation;

    if !request_builder.headers.contains_key(header::ACCEPT) {
        request_builder
            .headers
            .insert(header::ACCEPT, DOCUMENT_ACCEPT_HEADER_VALUE);
    }
    set_default_accept_language(&mut request_builder.headers);

    // Sanderling: the person opened this address with the browser itself, such as by typing it,
    // so no site sent them there. Servo said that another site did.
    if matches!(load_data.load_origin, LoadOrigin::Constellation) && !is_nested {
        // One that is loaded before anybody has opened it is behind a link of the same origin.
        let site = match load_data.referrer {
            Referrer::NoReferrer => "none",
            _ => "same-origin",
        };
        request_builder
            .headers
            .insert("Sec-Fetch-Site", HeaderValue::from_static(site));
        request_builder.user_activation = site == "none";
    }

    request_builder
}

/// Added for Sanderling: asks for the page behind a link when the button of the mouse goes down on
/// it. The click only comes when the button goes up again, about a tenth of a second later, and by
/// then the page is often there. The next request of this tab for the same address gets it from the
/// cache, see `servo_net::http_cache`.
///
/// Whoever moves the mouse away with the button down has not clicked. So this leaves out what looks
/// like it does something, for which sites should not use links, but do.
///
/// With [`FetchChannels::Hover`] the mouse is only over the link. The network side learns how often
/// a click follows, and may fetch the page then.
pub(crate) fn fetch_next_page_early(
    window: &Window,
    mut load_data: LoadData,
    channels: FetchChannels,
) {
    let document = window.Document();
    let url = &load_data.url;
    // Another site must not hear of somebody who only moves the mouse. This one can see that
    // anyway.
    if matches!(channels, FetchChannels::Hover(_)) && *document.origin().immutable() != url.origin()
    {
        return;
    }
    if !window.is_top_level() ||
        !matches!(url.scheme(), "http" | "https") ||
        url[..Position::AfterQuery] == document.url()[..Position::AfterQuery] ||
        may_do_something(url)
    {
        return;
    }
    // The embedder gives the address of this page to the next one.
    if matches!(channels, FetchChannels::Hover(_)) &&
        !matches!(load_data.referrer, Referrer::NoReferrer) &&
        load_data.referrer_policy != ReferrerPolicy::NoReferrer
    {
        let page = window.webview_id();
        let tells_only_origin = matches!(
            load_data.referrer_policy,
            ReferrerPolicy::Origin | ReferrerPolicy::StrictOrigin
        );
        let link = Some((url.clone(), tells_only_origin));
        window.send_to_embedder(EmbedderMsg::LinkToPrepare(page, link));
    }
    load_data.has_transient_activation = true;
    let url_list = vec![UrlWithBlobClaim::from_url_without_having_claimed_blob(
        load_data.url.clone(),
    )];
    if matches!(channels, FetchChannels::Hover(_)) {
        // Tells the site that nobody has opened the page yet. It may refuse then.
        load_data
            .headers
            .insert("Sec-Purpose", HeaderValue::from_static("prefetch"));
    }
    let request = page_request(
        &load_data,
        window.pipeline_id(),
        window.webview_id(),
        false,
        url_list,
    );
    let _ = window
        .as_global_scope()
        .resource_threads()
        .send(CoreResourceMsg::Fetch(request, channels));
}

/// Whether opening an address may do more than to show a page, by the words in it.
fn may_do_something(url: &ServoUrl) -> bool {
    const WORDS: [&str; 26] = [
        "accept",
        "activate",
        "add",
        "approve",
        "buy",
        "cancel",
        "cart",
        "checkout",
        "confirm",
        "deactivate",
        "delete",
        "disable",
        "download",
        "enable",
        "export",
        "logoff",
        "logout",
        "order",
        "remove",
        "reset",
        "signoff",
        "signout",
        "subscribe",
        "unsubscribe",
        "verify",
        "vote",
    ];
    let address = url[Position::BeforePath..Position::AfterQuery].to_ascii_lowercase();
    let words: Vec<_> = address
        .split(|letter: char| !letter.is_ascii_alphanumeric())
        .collect();
    let is_pair = |pair: &[&str]| matches!(pair, ["log" | "sign", "out" | "off"]);
    words.iter().any(|word| WORDS.contains(word)) || words.windows(2).any(is_pair)
}

/// <https://html.spec.whatwg.org/multipage/#determining-the-origin>
pub(crate) fn determine_the_origin(
    url: Option<&ServoUrl>,
    sandbox_flags: SandboxingFlagSet,
    source_origin: Option<MutableOrigin>,
) -> MutableOrigin {
    // Step 1. If sandboxFlags has its sandboxed origin browsing context flag set, then return a new opaque origin.
    let is_sandboxed =
        sandbox_flags.contains(SandboxingFlagSet::SANDBOXED_ORIGIN_BROWSING_CONTEXT_FLAG);
    if is_sandboxed {
        return MutableOrigin::new(ImmutableOrigin::new_opaque());
    }

    // Step 2. If url is null, then return a new opaque origin.
    let Some(url) = url else {
        return MutableOrigin::new(ImmutableOrigin::new_opaque());
    };

    // Step 3. If url is about:srcdoc, then:
    if url.as_str() == "about:srcdoc" {
        // Step 3.1 Assert: sourceOrigin is non-null.
        let source_origin =
            source_origin.expect("Can't have a null source origin for about:srcdoc");
        // Step 3.2 Return sourceOrigin
        return source_origin;
    }

    // Step 4. If url matches about:blank and sourceOrigin is non-null, then return sourceOrigin.
    if url.as_str() == "about:blank" &&
        let Some(source_origin) = source_origin
    {
        return source_origin;
    }

    // Step 5. Return url's origin.
    MutableOrigin::new(url.origin())
}

/// <https://html.spec.whatwg.org/multipage/#navigate-fragid>
fn navigate_to_fragment(
    cx: &mut JSContext,
    window: &Window,
    url: &ServoUrl,
    history_handling: NavigationHistoryBehavior,
    source: NavigateSource,
    navigation_state: NavigationState,
) {
    let doc = window.Document();
    // Step 1. Let navigation be navigable's active window's navigation API.
    // Step 2. Let destinationNavigationAPIState be navigable's active session history entry's navigation API state.
    // Step 3. If navigationAPIState is not null, then set destinationNavigationAPIState to navigationAPIState.
    let navigation = window.existing_navigation();
    let state = navigation_state.or_else(|| navigation.as_ref()?.current_state());
    let push_or_replace = if history_handling == NavigationHistoryBehavior::Replace {
        PushOrReplace::Replace
    } else {
        PushOrReplace::Push
    };

    // Step 4. Let continue be the result of firing a push/replace/reload navigate event
    // at navigation with navigationType set to historyHandling, isSameDocument set to true,
    // userInvolvement set to userInvolvement, sourceElement set to sourceElement,
    // destinationURL set to url, and navigationAPIState set to destinationNavigationAPIState.
    if let Some(navigation) = navigation {
        let kind = match push_or_replace {
            PushOrReplace::Push => NavigationType::Push,
            PushOrReplace::Replace => NavigationType::Replace,
        };
        let outcome =
            navigation.fire_for_place(cx, kind, url, true, source, state.clone(), None);
        // Step 5. If continue is false, then return.
        if outcome != Outcome::GoesOn {
            return;
        }
    }

    let history = window.History(cx);
    history.remember_scroll_position();
    // Step 6. Let historyEntry be a new session history entry, with
    // Step 7. Let entryToReplace be navigable's active session history entry if historyHandling is "replace", otherwise null.
    // Step 8. Let history be navigable's active document's history object.
    // Step 9. Let scriptHistoryIndex be history's index.
    // Step 10. Let scriptHistoryLength be history's length.
    // Step 11. If historyHandling is "push", then:
    // Step 13. Set navigable's active session history entry to historyEntry.
    // Step 12. Set navigable's active document's URL to url.
    let old_url = doc.url();
    history.enter_fragment(cx, url, push_or_replace, state);
    // Step 14. Update document for history step application given navigable's active document,
    // historyEntry, true, scriptHistoryIndex, scriptHistoryLength, and historyHandling.
    doc.update_document_for_history_step_application(&old_url, url);
    // Step 15. Scroll to the fragment given navigable's active document.
    let Some(fragment) = url.fragment() else {
        unreachable!("Must always have a fragment");
    };
    doc.scroll_to_the_fragment(cx, fragment);
    // Step 16. Let traversable be navigable's traversable navigable.
    // TODO
    // Step 17. Append the following session history synchronous navigation steps involving navigable to traversable:
    // TODO
}

/// <https://html.spec.whatwg.org/multipage/#navigate>
pub(crate) fn navigate(
    cx: &mut JSContext,
    window: &Window,
    history_handling: NavigationHistoryBehavior,
    force_reload: bool,
    mut load_data: LoadData,
    source: NavigateSource,
) {
    let document = window.Document();
    hold_blob_for_navigation(window.upcast(), &load_data);

    // <https://html.spec.whatwg.org/multipage/#process-a-navigate-fetch>
    if force_reload {
        // Step 7. If entry's document state's reload pending is true, then set request's reload-navigation flag.
        load_data.reload_navigation = true;
    }

    // Step 2. Let sourceSnapshotParams be the result of snapshotting source snapshot params given sourceDocument.
    // TODO: Fully implement 'sourceSnaphotParams'. For now, we only store the parameters that we
    // care about directly in 'LoadData'.
    // Sanderling: `window` is the one that is sent elsewhere. Who sends a frame or a window of
    // another document has noted whether the user acted there.
    load_data.has_transient_activation |= window.has_transient_activation();

    // Step 3. Let initiatorOriginSnapshot be sourceDocument's origin.
    let initiator_origin_snapshot = &load_data.load_origin;

    // Step 5. If sourceDocument's node navigable is not allowed by sandboxing to navigate navigable
    // given sourceSnapshotParams, then return.
    //
    // Changed for Sanderling: Servo did not check it, so that a frame with a `sandbox` attribute
    // could send the page around it elsewhere.
    if let Some(source) = load_data
        .creator_pipeline_id
        .filter(|source| *source != window.pipeline_id())
        .and_then(ScriptThread::find_document) &&
        !document.is_initial_about_blank() &&
        !is_allowed_by_sandboxing_to_navigate(&source, &window.window_proxy())
    {
        return warn!("The sandbox of a frame keeps it from sending another window elsewhere");
    }

    // Step 4 and 5
    let pipeline_id = window.pipeline_id();
    let window_proxy = window.window_proxy();
    if let Some(active) = window_proxy.currently_active() &&
        pipeline_id == active &&
        document.is_prompting_or_unloading()
    {
        return;
    }

    // Step 12. If historyHandling is "auto", then:
    let history_handling = if history_handling == NavigationHistoryBehavior::Auto {
        // Step 12.1. If url equals navigable's active document's URL, and
        // initiatorOriginSnapshot is same origin with targetNavigable's active document's
        // origin, then set historyHandling to "replace".
        //
        // Note: `targetNavigable` is not actually defined in the spec, "active document" is
        // assumed to be the correct reference based on WPT results
        if let LoadOrigin::Script(initiator_origin) = initiator_origin_snapshot {
            // Changed for Sanderling: a form that sends something makes a new entry in other browsers.
            if load_data.url == document.url() &&
                load_data.method == Method::GET &&
                initiator_origin.same_origin(&*document.origin())
            {
                NavigationHistoryBehavior::Replace
            } else {
                // Step 12.2. Otherwise, set historyHandling to "push".
                NavigationHistoryBehavior::Push
            }
        } else {
            // Step 12.2. Otherwise, set historyHandling to "push".
            NavigationHistoryBehavior::Push
        }
    } else {
        history_handling
    };

    // Step 13. If the navigation must be a replace given url and navigable's active
    // document, then set historyHandling to "replace".
    //
    // Inlines implementation of https://html.spec.whatwg.org/multipage/#the-navigation-must-be-a-replace
    let history_handling =
        if load_data.url.scheme() == "javascript" || document.is_initial_about_blank() {
            NavigationHistoryBehavior::Replace
        } else {
            history_handling
        };

    // Step 14. If all of the following are true:
    // > documentResource is null;
    // > response is null;
    if !force_reload
        // > url equals navigable's active session history entry's URL with exclude fragments set to true; and
        && load_data.url.as_url()[..Position::AfterQuery] ==
            document.url().as_url()[..Position::AfterQuery]
        // > url's fragment is non-null,
        && load_data.url.fragment().is_some()
    {
        // Step 14.1. Navigate to a fragment given navigable, url, historyHandling,
        // userInvolvement, sourceElement, navigationAPIState, and navigationId.
        let state = load_data.navigation_state;
        navigate_to_fragment(cx, window, &load_data.url, history_handling, source, state);
        // Step 14.2. Return.
        return;
    }

    // Added for Sanderling: the page hears of it, and may do it by itself. This is step 21, but the
    // steps before it already hold the page around this one up.
    if load_data.url.scheme() != "javascript" &&
        let Some(navigation) = window.existing_navigation() &&
        let LoadOrigin::Script(initiator_origin) = &load_data.load_origin &&
        initiator_origin.same_origin_domain(&document.origin().snapshot())
    {
        let kind = if force_reload {
            NavigationType::Reload
        } else if history_handling == NavigationHistoryBehavior::Replace {
            NavigationType::Replace
        } else {
            NavigationType::Push
        };
        let state = load_data
            .navigation_state
            .clone()
            .or_else(|| navigation.current_state().filter(|_| force_reload));
        let outcome =
            navigation.fire_for_place(cx, kind, &load_data.url, false, source, state, None);
        if outcome != Outcome::GoesOn {
            return;
        }
    }

    // Sanderling: a form that was sent before, but whose turn has not come yet, stays here, as in
    // Chromium.
    if load_data.url.scheme() != "javascript" {
        window.set_ongoing_navigation();
    }

    // Step 15. If navigable's parent is non-null, then set navigable's is delaying load events to true.
    let window_proxy = window.window_proxy();
    if window_proxy.parent().is_some() {
        window_proxy.start_delaying_load_events_mode();
    }

    // Step 16. Let targetSnapshotParams be the result of snapshotting target
    // snapshot params given navigable.
    let target_snapshot_params = snapshot_target_snapshot_params(&window_proxy);

    // Step 17. Invoke WebDriver BiDi navigation started with navigable
    // and a new WebDriver BiDi navigation status whose id is navigationId,
    // status is "pending", and url is url.
    // TODO

    // Step 18. If navigable's ongoing navigation is "traversal", then:
    // TODO
    // Step 19. Set the ongoing navigation for navigable to navigationId.
    // TODO

    // Step 20. If url's scheme is "javascript", then:
    if load_data.url.scheme() == "javascript" {
        // Step 20.1. Queue a global task on the navigation and traversal task source given
        // navigable's active window to navigate to a javascript: URL given navigable, url,
        // historyHandling, sourceSnapshotParams, initiatorOriginSnapshot, userInvolvement,
        // cspNavigationType, initialInsertion, and navigationId.

        let Some(initiator_pipeline_id) = load_data.creator_pipeline_id else {
            unreachable!("javascript: URL navigations must have a creator pipeline");
        };
        let Some(initiator_window) = ScriptThread::find_window(initiator_pipeline_id) else {
            warn!("Can't find global for navigation initiator");
            return;
        };

        let target_window = Trusted::new(window);
        let mut load_data = load_data;
        let initiator_window = Trusted::new(&*initiator_window);
        let task = task!(navigate_javascript: move |cx| {
            // Important re security. See https://github.com/servo/servo/issues/23373
            let target_window = target_window.root();
            let initiator_window = initiator_window.root();
            if ScriptThread::navigate_to_javascript_url(cx, initiator_window.upcast(), target_window.upcast(), &mut load_data, None, None) {
                target_window.count_departure();
                target_window
                    .as_global_scope()
                    .script_to_constellation_chan()
                    .send(ScriptToConstellationMessage::LoadUrl(load_data, history_handling, target_snapshot_params))
                    .unwrap();
            } else {
                // Note: not in the spec, but required to avoid timeouts in
                // tests that navigate to javascript: URLs that don't result
                // in documents: https://github.com/whatwg/html/issues/12773
                let window_proxy = target_window.window_proxy();
                if window_proxy.parent().is_some() {
                    window_proxy.stop_delaying_load_events_mode();
                }
            }
        });
        window
            .as_global_scope()
            .task_manager()
            .navigation_and_traversal_task_source()
            .queue(task);
        // Step 20.2. Return.
        return;
    }

    // Step 23. If sourceDocument is navigable's container document, then reserve deferred
    // fetch quota for navigable's container given url's origin.
    // TODO: Implement this.

    // Step 24. In parallel, run these steps:
    //
    // TODO: in parallel

    // Step 24.1. Let unloadPromptCanceled be the result of checking if unloading
    // is canceled for navigable's active document's inclusive descendant navigables.
    let unload_prompt_canceled = document.check_if_unloading_is_cancelled(cx, false);
    // Step 24.2. If unloadPromptCanceled is not "continue",
    // or navigable's ongoing navigation is no longer navigationId:
    //
    // TODO: Check for ongoing navigation
    if !unload_prompt_canceled {
        // Step 24.2.1. Invoke WebDriver BiDi navigation failed with navigable
        // and a new WebDriver BiDi navigation status whose id is navigationId,
        // status is "canceled", and url is url.
        // TODO
        // Step 24.2.2. Abort these steps.
        return;
    }

    // Step 24.4. Queue a global task on the navigation and traversal task source given
    // navigable's active window to abort a document and its descendants given navigable's
    // active document.
    let trusted_document = Trusted::new(&*document);
    window
        .task_manager()
        .navigation_and_traversal_task_source()
        .queue(task!(abort_a_document_and_its_descendants: move |cx| {
            trusted_document.root().abort_a_document_and_its_descendants(cx, AbortReason::Navigate);
        }));

    // Step 24.9. Attempt to populate the history entry's document for historyEntry,
    // given navigable, "navigate", sourceSnapshotParams, targetSnapshotParams,
    // userInvolvement, navigationId, navigationParams, cspNavigationType,
    // with allowPOST set to true and completionSteps set to the following step:
    window.count_departure();
    window.send_to_constellation(ScriptToConstellationMessage::LoadUrl(
        load_data,
        history_handling,
        target_snapshot_params,
    ));
}

/// Added for Sanderling: <https://html.spec.whatwg.org/multipage/#allowed-to-navigate>
pub(crate) fn is_allowed_by_sandboxing_to_navigate(source: &Document, target: &WindowProxy) -> bool {
    let flags = source.active_sandboxing_flag_set();
    if flags.is_empty() {
        return true;
    }
    let Some(source_proxy) = source.browsing_context() else {
        return false;
    };
    let is_in = |mut inner: &WindowProxy, outer: &WindowProxy| loop {
        if inner.browsing_context_id() == outer.browsing_context_id() {
            return true;
        }
        match inner.parent() {
            Some(parent) => inner = parent,
            None => return false,
        }
    };
    // Step 1. If source is target, then return true.
    // Step 2. If source is an ancestor of target, then return true.
    if is_in(target, &source_proxy) {
        return true;
    }
    // Step 3. If target is an ancestor of source, then:
    if target.parent().is_none() && is_in(&source_proxy, target) {
        // Step 3.2. If sourceSnapshotParams's has transient activation is true, and its sandboxing
        // flags has the flag for top-level navigation with user activation, then return false.
        // Step 3.3. The same without activation.
        let flag = if source.window().has_transient_activation() {
            SandboxingFlagSet::SANDBOXED_TOP_LEVEL_NAVIGATION_WITH_USER_ACTIVATION_BROWSING_CONTEXT_FLAG
        } else {
            SandboxingFlagSet::SANDBOXED_TOP_LEVEL_NAVIGATION_WITHOUT_USER_ACTIVATION_BROWSING_CONTEXT_FLAG
        };
        return !flags.contains(flag);
    }
    // Step 4.1. If source is target's one permitted sandboxed navigator, then return true.
    if target.parent().is_none() &&
        target.opener_id() == Some(source_proxy.browsing_context_id())
    {
        return true;
    }
    // Step 5. If sourceSnapshotParams's sandboxing flags has the sandboxed navigation browsing
    // context flag, then return false.
    !flags.contains(SandboxingFlagSet::SANDBOXED_NAVIGATION_BROWSING_CONTEXT_FLAG)
}

/// Added for Sanderling: sends a window of another process to where `load_data` leads. This only
/// has the checks that belong to `source`; the constellation decides whether it may, and that
/// process has the rest of [`navigate`], in [`leave_for_other`].
///
/// Returns whether the `sandbox` attribute of a frame allows it.
pub(crate) fn navigate_elsewhere(
    source: &Document,
    target: &WindowProxy,
    history_handling: NavigationHistoryBehavior,
    mut load_data: LoadData,
) -> bool {
    if !is_allowed_by_sandboxing_to_navigate(source, target) {
        return false;
    }
    let window = source.window();
    load_data.has_transient_activation = window.has_transient_activation();
    hold_blob_for_navigation(window.upcast(), &load_data);
    window.send_to_constellation(ScriptToConstellationMessage::NavigateWindow(
        target.browsing_context_id(),
        load_data,
        history_handling,
        window.has_sticky_activation(),
    ));
    true
}

/// Added for Sanderling: the page of `window` is sent elsewhere by one of another process. These
/// are the steps of [`navigate`] that need the page that is there.
pub(crate) fn leave_for_other(
    cx: &mut JSContext,
    window: &Window,
    history_handling: NavigationHistoryBehavior,
    place_in_page: Option<ServoUrl>,
) {
    let document = window.Document();
    if document.is_prompting_or_unloading() {
        return;
    }
    // Steps 12 and 13. An address of another page is always pushed for "auto", as the two origins
    // are not the same.
    let history_handling = if document.is_initial_about_blank() {
        NavigationHistoryBehavior::Replace
    } else if history_handling == NavigationHistoryBehavior::Auto {
        NavigationHistoryBehavior::Push
    } else {
        history_handling
    };
    if let Some(url) = place_in_page {
        let source = NavigateSource::default();
        return navigate_to_fragment(cx, window, &url, history_handling, source, None);
    }
    let window_proxy = window.window_proxy();
    if window_proxy.parent().is_some() {
        window_proxy.start_delaying_load_events_mode();
    }
    let target_snapshot_params = snapshot_target_snapshot_params(&window_proxy);
    if !document.check_if_unloading_is_cancelled(cx, false) {
        return;
    }
    let trusted_document = Trusted::new(&*document);
    window
        .task_manager()
        .navigation_and_traversal_task_source()
        .queue(task!(abort_a_document_and_its_descendants: move |cx| {
            trusted_document.root().abort_a_document_and_its_descendants(cx, AbortReason::Navigate);
        }));
    window.count_departure();
    let is_top_level = window.is_top_level();
    window.send_to_constellation(ScriptToConstellationMessage::LeavesForOther(
        history_handling,
        LeavingWindow {
            target_snapshot_params,
            creation_sandboxing_flag_set: document
                .creation_sandboxing_flag_set_considering_parent_iframe(),
            inherited_secure_context: (!is_top_level).then(|| window.IsSecureContext()),
            has_trustworthy_ancestor_origin: !is_top_level &&
                document.has_trustworthy_ancestor_origin(),
        },
    ));
}

/// <https://html.spec.whatwg.org/multipage/#determining-the-creation-sandboxing-flags>
pub(crate) fn determine_creation_sandboxing_flags(
    browsing_context: Option<&WindowProxy>,
    element: Option<&Element>,
) -> SandboxingFlagSet {
    // To determine the creation sandboxing flags for a browsing context
    // browsing context, given null or an element embedder, return the union
    // of the flags that are present in the following sandboxing flag sets:
    match element {
        // If embedder is null, then: the flags set on browsing context's
        // popup sandboxing flag set.
        None => browsing_context
            .and_then(|browsing_context| browsing_context.document())
            .map(|document| document.active_sandboxing_flag_set())
            .unwrap_or(SandboxingFlagSet::empty()),
        Some(element) => {
            // If embedder is an element, then: the flags set on embedder's
            // iframe sandboxing flag set.
            // If embedder is an element, then: the flags set on embedder's
            // node document's active sandboxing flag set.
            element
                .downcast::<HTMLIFrameElement>()
                .map(|iframe| iframe.sandboxing_flag_set())
                .unwrap_or(SandboxingFlagSet::empty())
                .union(element.owner_document().active_sandboxing_flag_set())
        },
    }
}

/// <https://html.spec.whatwg.org/multipage/#determining-the-iframe-element-referrer-policy>
pub(crate) fn determine_iframe_element_referrer_policy(
    element: Option<&Element>,
) -> ReferrerPolicy {
    // Step 1. If embedder is an iframe element, then return embedder's referrerpolicy
    // attribute's state's corresponding keyword.
    element
        .and_then(|element| element.downcast::<HTMLIFrameElement>())
        .map(|iframe| {
            let token = iframe.ReferrerPolicy();
            ReferrerPolicy::from(&*token.str())
        })
        // Step 2. Return the empty string.
        .unwrap_or(ReferrerPolicy::EmptyString)
}

/// <https://html.spec.whatwg.org/multipage/#snapshotting-target-snapshot-params>
pub(crate) fn snapshot_target_snapshot_params(navigable: &WindowProxy) -> TargetSnapshotParams {
    // TODO(jdm): This doesn't work for cross-origin parent frames.
    let container = navigable.frame_element();
    // the result of determining the creation sandboxing flags given targetNavigable's
    // active browsing context and targetNavigable's container
    let sandboxing_flags = determine_creation_sandboxing_flags(Some(navigable), container);
    // the result of determining the iframe element referrer policy given
    // targetNavigable's container
    let iframe_element_referrer_policy = determine_iframe_element_referrer_policy(container);
    TargetSnapshotParams {
        sandboxing_flags,
        iframe_element_referrer_policy,
    }
}
