/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::borrow::{Borrow, ToOwned};
use std::cell::Cell;
use std::default::Default;
use std::rc::Rc;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};

use bytes::BytesMut;
use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix, local_name};
use js::context::{JSContext, NoGC};
use js::rust::HandleObject;
use net_traits::blob_url_store::UrlWithBlobClaim;
use net_traits::image_cache::{
    ImageCacheResult, ImageOrMetadataAvailable, ImageResponse, PendingImageId,
};
use net_traits::request::{Destination, Initiator, ParserMetadata, Referrer, RequestBuilder};
use net_traits::{CoreResourceMsg, FetchChannels, NetworkError, ReferrerPolicy};
use script_bindings::cell::DomRefCell;
use script_bindings::root::Dom;
use servo_arc::Arc;
use servo_base::generic_channel::GenericSend;
use style::attr::AttrValue;
use style::media_queries::MediaList as StyleMediaList;
use style::stylesheets::{Stylesheet, StylesheetInDocument};
use stylo_atoms::Atom;

use crate::css::stylesheet_loader::{
    ElementStylesheetLoader, StylesheetContextSource, StylesheetOwner,
};
use crate::dom::bindings::codegen::Bindings::DOMTokenListBinding::DOMTokenList_Binding::DOMTokenListMethods;
use crate::dom::bindings::codegen::Bindings::DocumentBinding::{
    DocumentMethods, DocumentReadyState,
};
use crate::dom::bindings::codegen::Bindings::HTMLLinkElementBinding::HTMLLinkElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::bindings::str::{DOMString, USVString};
use crate::dom::css::cssstylesheet::CSSStyleSheet;
use crate::dom::css::stylesheet::StyleSheet as DOMStyleSheet;
use crate::dom::css::stylesheetcontentscache::{
    StylesheetContentsCache, StylesheetContentsCacheKey,
};
use crate::dom::css::stylesheetlist::StyleSheetListOwner;
use crate::dom::document::Document;
use crate::dom::document::favicon::FaviconFetchContext;
use crate::dom::documentorshadowroot::StylesheetSource;
use crate::dom::domtokenlist::DOMTokenList;
use crate::dom::element::attributes::storage::AttrRef;
use crate::dom::element::{
    AttributeMutation, Element, ElementCreator, cors_setting_for_element,
    cors_settings_attribute_credential_mode, referrer_policy_for_element,
    reflect_cross_origin_attribute, reflect_referrer_policy_attribute, set_cross_origin_attribute,
};
use crate::dom::html::document_metadata::processingoptions::{
    LinkFetchContext, LinkFetchContextType, LinkProcessingOptions,
};
use crate::dom::html::htmlelement::HTMLElement;
use crate::dom::html::links::relations::LinkRelations;
use crate::dom::medialist::MediaList;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::node::{BindContext, Node, NodeTraits, UnbindContext};
use crate::dom::srcset::SourceSet;
use crate::dom::types::EventTarget;
use crate::scripting::fetching_options::ScriptFetchOptions;
use crate::scripting::script_module::fetch_a_modulepreload_module;
use crate::url::ensure_blob_referenced_by_url_is_kept_alive;

#[derive(Clone, Copy, JSTraceable, MallocSizeOf, PartialEq)]
pub(crate) struct RequestGenerationId(u32);

impl RequestGenerationId {
    fn increment(self) -> RequestGenerationId {
        RequestGenerationId(self.0 + 1)
    }
}

#[dom_struct]
pub(crate) struct HTMLLinkElement {
    htmlelement: HTMLElement,
    /// The relations as specified by the "rel" attribute
    rel_list: MutNullableDom<DOMTokenList>,

    /// The link relations as they are used in practice.
    ///
    /// The reason this is separate from [HTMLLinkElement::rel_list] is that
    /// a literal list is a bit unwieldy and that there are corner cases to consider
    /// (Like `rev="made"` implying an author relationship that is not represented in rel_list)
    #[no_trace]
    relations: Cell<LinkRelations>,

    #[conditional_malloc_size_of]
    #[no_trace]
    stylesheet: DomRefCell<Option<Arc<Stylesheet>>>,
    /// Sanderling: cache key when `stylesheet` shares cached `StylesheetContents`.
    #[no_trace]
    stylesheetcontents_cache_key: DomRefCell<Option<StylesheetContentsCacheKey>>,
    cssom_stylesheet: MutNullableDom<CSSStyleSheet>,

    /// <https://html.spec.whatwg.org/multipage/#a-style-sheet-that-is-blocking-scripts>
    parser_inserted: Cell<bool>,
    /// Whether any of the loads have failed.
    any_failed_load: Cell<bool>,
    /// <https://html.spec.whatwg.org/multipage/#explicitly-enabled>
    is_explicitly_enabled: Cell<bool>,
    /// Whether the previous type matched with the destination
    previous_type_matched: Cell<bool>,
    /// The number of loads that this link element has triggered (could be more
    /// than one because of imports) and have not yet finished.
    pending_loads: Cell<u32>,
    /// A monotonically increasing counter that keeps track of which stylesheet to apply.
    request_generation_id: Cell<RequestGenerationId>,

    /// Whether the previous media environment matched with the media query
    previous_media_environment_matched: Cell<bool>,
    /// Line number this element was created on
    line_number: u64,
    /// <https://html.spec.whatwg.org/multipage/#source-set>
    source_set: DomRefCell<SourceSet>,
    /// <https://html.spec.whatwg.org/multipage/#dom-link-blocking>
    blocking: MutNullableDom<DOMTokenList>,
    /// <https://html.spec.whatwg.org/multipage/#dom-link-sizes>
    sizes: MutNullableDom<DOMTokenList>,
}

impl HTMLLinkElement {
    fn new_inherited(
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        creator: ElementCreator,
    ) -> HTMLLinkElement {
        HTMLLinkElement {
            htmlelement: HTMLElement::new_inherited(local_name, prefix, document),
            rel_list: Default::default(),
            relations: Cell::new(LinkRelations::empty()),
            parser_inserted: Cell::new(creator.is_parser_created()),
            stylesheet: DomRefCell::new(None),
            stylesheetcontents_cache_key: DomRefCell::new(None),
            cssom_stylesheet: MutNullableDom::new(None),
            pending_loads: Cell::new(0),
            any_failed_load: Cell::new(false),
            request_generation_id: Cell::new(RequestGenerationId(0)),
            is_explicitly_enabled: Cell::new(false),
            previous_type_matched: Cell::new(true),
            previous_media_environment_matched: Cell::new(true),
            line_number: creator.return_line_number(),
            source_set: DomRefCell::new(SourceSet::new()),
            blocking: Default::default(),
            sizes: Default::default(),
        }
    }

    pub(crate) fn new(
        cx: &mut js::context::JSContext,
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        proto: Option<HandleObject>,
        creator: ElementCreator,
    ) -> DomRoot<HTMLLinkElement> {
        Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(HTMLLinkElement::new_inherited(
                local_name, prefix, document, creator,
            )),
            document,
            proto,
        )
    }

    pub(crate) fn get_request_generation_id(&self) -> RequestGenerationId {
        self.request_generation_id.get()
    }

    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    fn remove_stylesheet(&self, no_gc: &NoGC) {
        self.clean_stylesheet_ownership(no_gc);
        if let Some(stylesheet) = self.stylesheet.safe_borrow_mut(no_gc).take() {
            let _ = self
                .stylesheetcontents_cache_key
                .safe_borrow_mut(no_gc)
                .take();
            let owner = self.stylesheet_list_owner();
            owner.remove_stylesheet(
                StylesheetSource::Element(Dom::from_ref(self.upcast())),
                &stylesheet,
            );
            match owner {
                StyleSheetListOwner::Document(document) => document.note_stylesheet_change(no_gc),
                StyleSheetListOwner::ShadowRoot(root) => root.invalidate_stylesheets(no_gc),
            }
        }
    }

    // FIXME(emilio): These methods are duplicated with
    // HTMLStyleElement::set_stylesheet.
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    pub(crate) fn set_stylesheet(
        &self,
        no_gc: &NoGC,
        new_stylesheet: Arc<Stylesheet>,
        cache_key: Option<StylesheetContentsCacheKey>,
    ) {
        if self.stylesheet.borrow().is_some() {
            self.clean_stylesheet_ownership(no_gc);
        }
        let owner = self.stylesheet_list_owner();
        if let Some(old_stylesheet) = self
            .stylesheet
            .safe_borrow_mut(no_gc)
            .replace(new_stylesheet.clone())
        {
            owner.remove_stylesheet(
                StylesheetSource::Element(Dom::from_ref(self.upcast())),
                &old_stylesheet,
            );
        }
        *self.stylesheetcontents_cache_key.safe_borrow_mut(no_gc) = cache_key;
        owner.add_owned_stylesheet(no_gc, self.upcast(), new_stylesheet);
    }

    /// Sanderling: copy-on-write before CSSOM mutation when this `<link>` shares cached
    /// `StylesheetContents` in `StylesheetContentsCache`.
    pub(crate) fn will_modify(&self, no_gc: &NoGC) {
        if let Some(stylesheet_with_owned_contents) = self.create_owned_contents_stylesheet(no_gc) {
            if let Some(old_stylesheet) = self.stylesheet.safe_borrow_mut(no_gc).take() {
                self.stylesheet_list_owner().remove_stylesheet(
                    StylesheetSource::Element(Dom::from_ref(self.upcast())),
                    &old_stylesheet,
                );
            }
            if let Some(cssom_stylesheet) = self.cssom_stylesheet.get() {
                let guard = stylesheet_with_owned_contents.shared_lock.read();
                cssom_stylesheet.update_style_stylesheet(&stylesheet_with_owned_contents, &guard);
            }
            *self.stylesheet.safe_borrow_mut(no_gc) = Some(stylesheet_with_owned_contents.clone());
            *self.stylesheetcontents_cache_key.safe_borrow_mut(no_gc) = None;
            self.stylesheet_list_owner().add_owned_stylesheet(
                no_gc,
                self.upcast(),
                stylesheet_with_owned_contents,
            );
        }
    }

    fn create_owned_contents_stylesheet(&self, no_gc: &NoGC) -> Option<Arc<Stylesheet>> {
        let cache_key = self
            .stylesheetcontents_cache_key
            .safe_borrow_mut(no_gc)
            .take()?;
        if StylesheetContentsCache::take_unique_ownership(&cache_key) {
            return None;
        }

        let stylesheet_with_shared_contents = self.stylesheet.borrow().clone()?;
        let lock = stylesheet_with_shared_contents.shared_lock.clone();
        let guard = stylesheet_with_shared_contents.shared_lock.read();
        let stylesheet_with_owned_contents = Arc::new(Stylesheet {
            contents: lock.wrap(
                stylesheet_with_shared_contents
                    .contents(&guard)
                    .deep_clone(&lock, None, &guard),
            ),
            shared_lock: lock,
            media: stylesheet_with_shared_contents.media.clone(),
            disabled: AtomicBool::new(
                stylesheet_with_shared_contents
                    .disabled
                    .load(Ordering::SeqCst),
            ),
        });

        Some(stylesheet_with_owned_contents)
    }

    pub(crate) fn get_stylesheet(&self) -> Option<Arc<Stylesheet>> {
        self.stylesheet.borrow().clone()
    }

    pub(crate) fn get_cssom_stylesheet(
        &self,
        cx: &mut JSContext,
    ) -> Option<DomRoot<CSSStyleSheet>> {
        self.get_stylesheet().map(|sheet| {
            self.cssom_stylesheet.or_init(|| {
                CSSStyleSheet::new(
                    cx,
                    &self.owner_window(),
                    Some(self.upcast::<Element>()),
                    DOMString::from_static("text/css"),
                    Some(self.Href().into()),
                    sheet,
                    None, // constructor_document
                )
            })
        })
    }

    pub(crate) fn is_alternate(&self) -> bool {
        self.relations.get().contains(LinkRelations::ALTERNATE) &&
            !self
                .upcast::<Element>()
                .get_string_attribute(&local_name!("title"))
                .is_empty()
    }

    pub(crate) fn is_effectively_disabled(&self) -> bool {
        (self.is_alternate() && !self.is_explicitly_enabled.get()) ||
            self.upcast::<Element>()
                .has_attribute(&local_name!("disabled"))
    }

    fn clean_stylesheet_ownership(&self, no_gc: &NoGC) {
        if let Some(cssom_stylesheet) = self.cssom_stylesheet.get() {
            // Sanderling: ensure a detached CSSOM `CSSStyleSheet` gets owned `StylesheetContents`
            // if it was backed by a shared cache entry, preventing later mutations from corrupting
            // other documents or the cache.
            if let Some(stylesheet) = self.create_owned_contents_stylesheet(no_gc) {
                let guard = stylesheet.shared_lock.read();
                cssom_stylesheet.update_style_stylesheet(&stylesheet, &guard);
            }
            cssom_stylesheet.set_owner_node(None);
        }
        self.cssom_stylesheet.set(None);
    }
}

impl VirtualMethods for HTMLLinkElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<HTMLElement>() as &dyn VirtualMethods)
    }

    fn attribute_mutated(
        &self,
        cx: &mut js::context::JSContext,
        attr: AttrRef<'_>,
        mutation: AttributeMutation,
    ) {
        self.super_type()
            .unwrap()
            .attribute_mutated(cx, attr, mutation);

        let local_name = attr.local_name();
        let is_removal = mutation.is_removal();
        match *local_name {
            local_name!("disabled") => {
                self.handle_disabled_attribute_change(cx.no_gc(), is_removal);
                return;
            },
            local_name!("rel") | local_name!("rev") => {
                let previous_relations = self.relations.get();
                self.relations
                    .set(LinkRelations::for_element(self.upcast()));

                // If relations haven't changed, we shouldn't do anything
                if previous_relations == self.relations.get() {
                    return;
                }
            },
            _ => {},
        }

        let node = self.upcast::<Node>();
        if !node.is_connected() {
            return;
        }

        // For stylesheets, we should only refetch when the actual attribute value
        // has been changed.
        if self.relations.get().contains(LinkRelations::STYLESHEET) &&
            let AttributeMutation::Set(Some(previous_value)) = mutation &&
            **previous_value == **attr.value()
        {
            return;
        }

        match *local_name {
            local_name!("rel") | local_name!("rev") => {
                // https://html.spec.whatwg.org/multipage/#link-type-stylesheet:fetch-and-process-the-linked-resource
                // > When the external resource link is created on a link element that is already browsing-context connected.
                if self.relations.get().contains(LinkRelations::STYLESHEET) {
                    self.handle_stylesheet_url(cx);
                } else {
                    self.remove_stylesheet(cx.no_gc());
                }

                if self.relations.get().contains(LinkRelations::MODULE_PRELOAD) {
                    self.fetch_and_process_modulepreload(cx);
                }

                if self.relations.get().contains(LinkRelations::ICON) {
                    self.owner_document().set_ever_had_favicon_link(true);
                }

                // Sanderling: <https://html.spec.whatwg.org/multipage/#link-type-preconnect>
                if self.relations.get().contains(LinkRelations::PRECONNECT) {
                    self.handle_preconnect_url();
                }
            },
            local_name!("href") => {
                // https://html.spec.whatwg.org/multipage/#attr-link-href
                // > If both the href and imagesrcset attributes are absent, then the element does not define a link.
                if is_removal {
                    if self.relations.get().contains(LinkRelations::STYLESHEET) {
                        self.remove_stylesheet(cx.no_gc());
                    }
                    return;
                }
                // https://html.spec.whatwg.org/multipage/#link-type-stylesheet:fetch-and-process-the-linked-resource
                // > When the href attribute of the link element of an external resource link
                // > that is already browsing-context connected is changed.
                if self.relations.get().contains(LinkRelations::STYLESHEET) {
                    self.handle_stylesheet_url(cx);
                }

                if self.relations.get().contains(LinkRelations::ICON) {
                    self.handle_favicon_url(&attr.value());
                }

                // https://html.spec.whatwg.org/multipage/#link-type-prefetch
                // When the href attribute of the link element of an external resource link
                // that is already browsing-context connected is changed.
                if self.relations.get().contains(LinkRelations::PREFETCH) {
                    self.fetch_and_process_prefetch_link(&attr.value());
                }

                // https://html.spec.whatwg.org/multipage/#link-type-preload
                // When the href attribute of the link element of an external resource link
                // that is already browsing-context connected is changed.
                if self.relations.get().contains(LinkRelations::PRELOAD) {
                    self.handle_preload_url(cx.no_gc());
                }

                // https://html.spec.whatwg.org/multipage/#link-type-modulepreload
                if self.relations.get().contains(LinkRelations::MODULE_PRELOAD) {
                    self.fetch_and_process_modulepreload(cx);
                }

                // Sanderling: <https://html.spec.whatwg.org/multipage/#link-type-preconnect>
                if self.relations.get().contains(LinkRelations::PRECONNECT) {
                    self.handle_preconnect_url();
                }
            },
            local_name!("imagesrcset") => {
                self.source_set
                    .safe_borrow_mut(cx.no_gc())
                    .update_source_set(cx.no_gc(), self.upcast::<Element>());
            },
            local_name!("imagesizes") => {
                if self
                    .upcast::<Element>()
                    .has_attribute(&local_name!("imagesrcset"))
                {
                    self.source_set
                        .safe_borrow_mut(cx.no_gc())
                        .update_source_set(cx.no_gc(), self.upcast::<Element>());
                }
            },
            local_name!("sizes") if self.relations.get().contains(LinkRelations::ICON) => {
                self.handle_favicon_url(&attr.value());
            },
            local_name!("crossorigin") => {
                // https://html.spec.whatwg.org/multipage/#link-type-prefetch
                // When the crossorigin attribute of the link element of an external resource link
                // that is already browsing-context connected is set, changed, or removed.
                if self.relations.get().contains(LinkRelations::PREFETCH) {
                    self.fetch_and_process_prefetch_link(&attr.value());
                }

                // https://html.spec.whatwg.org/multipage/#link-type-stylesheet
                // When the crossorigin attribute of the link element of an external resource link
                // that is already browsing-context connected is set, changed, or removed.
                if self.relations.get().contains(LinkRelations::STYLESHEET) {
                    self.handle_stylesheet_url(cx);
                }
            },
            local_name!("as") => {
                // https://html.spec.whatwg.org/multipage/#link-type-preload
                // When the as attribute of the link element of an external resource link
                // that is already browsing-context connected is changed.
                if self.relations.get().contains(LinkRelations::PRELOAD) &&
                    let AttributeMutation::Set(Some(_)) = mutation
                {
                    self.handle_preload_url(cx.no_gc());
                }
            },
            local_name!("type") => {
                // https://html.spec.whatwg.org/multipage/#link-type-stylesheet:fetch-and-process-the-linked-resource
                // When the type attribute of the link element of an external resource link that
                // is already browsing-context connected is set or changed to a value that does
                // not or no longer matches the Content-Type metadata of the previous obtained
                // external resource, if any.
                //
                // TODO: Match Content-Type metadata to check if it needs to be updated
                if self.relations.get().contains(LinkRelations::STYLESHEET) {
                    self.handle_stylesheet_url(cx);
                }

                // https://html.spec.whatwg.org/multipage/#link-type-preload
                // When the type attribute of the link element of an external resource link that
                // is already browsing-context connected, but was previously not obtained due to
                // the type attribute specifying an unsupported type for the request destination,
                // is set, removed, or changed.
                if self.relations.get().contains(LinkRelations::PRELOAD) &&
                    !self.previous_type_matched.get()
                {
                    self.handle_preload_url(cx.no_gc());
                }
            },
            local_name!("media") => {
                // https://html.spec.whatwg.org/multipage/#link-type-preload
                // When the media attribute of the link element of an external resource link that
                // is already browsing-context connected, but was previously not obtained due to
                // the media attribute not matching the environment, is changed or removed.
                if self.relations.get().contains(LinkRelations::PRELOAD) &&
                    !self.previous_media_environment_matched.get()
                {
                    match mutation {
                        AttributeMutation::Removed | AttributeMutation::Set(Some(_)) => {
                            self.handle_preload_url(cx.no_gc())
                        },
                        _ => {},
                    };
                } else if self.relations.get().contains(LinkRelations::STYLESHEET) &&
                    let Some(ref stylesheet) = *self.stylesheet.safe_borrow_mut(cx.no_gc())
                {
                    let document = self.owner_document();
                    let shared_lock = document.style_shared_author_lock().clone();
                    let mut guard = shared_lock.write();
                    let media = stylesheet.media.write_with(&mut guard);
                    match mutation {
                        AttributeMutation::Set(_) => {
                            *media = MediaList::parse_media_list(&attr.value(), document.window())
                        },
                        AttributeMutation::Removed => *media = StyleMediaList::empty(),
                    };
                    self.owner_document().invalidate_stylesheets(cx.no_gc());
                }

                let matches_media_environment =
                    MediaList::matches_environment(&self.owner_document(), &attr.value());
                self.previous_media_environment_matched
                    .set(matches_media_environment);
            },
            _ => {},
        }
    }

    fn parse_plain_attribute(&self, name: &LocalName, value: DOMString) -> AttrValue {
        match name {
            &local_name!("rel") => AttrValue::from_serialized_tokenlist(value.into()),
            _ => self
                .super_type()
                .unwrap()
                .parse_plain_attribute(name, value),
        }
    }

    fn bind_to_tree(&self, cx: &mut JSContext, context: &BindContext) {
        if let Some(s) = self.super_type() {
            s.bind_to_tree(cx, context);
        }

        let element = self.upcast::<Element>();
        let href = element.get_attribute_string_value(&local_name!("href"));

        if context.tree_connected && self.relations.get().contains(LinkRelations::ICON) {
            self.owner_document().set_ever_had_favicon_link(true);
        }

        if context.tree_connected &&
            (href.as_ref().is_some_and(|x| !x.is_empty()) ||
                element.has_attribute(&local_name!("imagesrcset")))
        {
            let relations = self.relations.get();
            // https://html.spec.whatwg.org/multipage/#link-type-stylesheet:fetch-and-process-the-linked-resource
            // > When the external resource link's link element becomes browsing-context connected.
            if let Some(href) = href {
                if relations.contains(LinkRelations::STYLESHEET) {
                    self.handle_stylesheet_url(cx);
                }

                if relations.contains(LinkRelations::ICON) {
                    self.handle_favicon_url(&href);
                }

                if relations.contains(LinkRelations::PREFETCH) {
                    self.fetch_and_process_prefetch_link(&href);
                }

                // Sanderling: <https://html.spec.whatwg.org/multipage/#link-type-preconnect>
                if relations.contains(LinkRelations::PRECONNECT) {
                    self.handle_preconnect_url();
                }

                // https://html.spec.whatwg.org/multipage/#link-type-modulepreload
                if relations.contains(LinkRelations::MODULE_PRELOAD) {
                    let link = DomRoot::from_ref(self);
                    self.owner_document().add_delayed_task(
                        task!(FetchModulePreload: |cx, link: DomRoot<HTMLLinkElement>| {
                            link.fetch_and_process_modulepreload(cx);
                        }),
                    );
                }
            }

            if relations.contains(LinkRelations::PRELOAD) {
                self.handle_preload_url(cx.no_gc());
            }
        }
    }

    fn unbind_from_tree(&self, cx: &mut js::context::JSContext, context: &UnbindContext) {
        if let Some(s) = self.super_type() {
            s.unbind_from_tree(cx, context);
        }

        self.remove_stylesheet(cx.no_gc());
    }
}

impl HTMLLinkElement {
    fn compute_destination_for_attribute(&self) -> Option<Destination> {
        // Let destination be the result of translating the keyword
        // representing the state of el's as attribute.
        let element = self.upcast::<Element>();
        element
            .get_attribute_string_ref(&local_name!("as"))
            .and_then(|attr| {
                let attr = attr.as_attr_ref().value();
                LinkProcessingOptions::translate_a_preload_destination(&attr)
            })
    }

    /// <https://html.spec.whatwg.org/multipage/#create-link-options-from-element>
    fn processing_options(&self) -> LinkProcessingOptions {
        let element = self.upcast::<Element>();

        // Step 1. Let document be el's node document.
        let document = self.upcast::<Node>().owner_doc();
        let global = document.owner_global();

        // Step 2. Let options be a new link processing options
        let mut options = LinkProcessingOptions {
            href: String::new(),
            destination: Destination::None,
            integrity: String::new(),
            link_type: String::new(),
            cryptographic_nonce_metadata: self.upcast::<Element>().nonce_value(),
            cross_origin: cors_setting_for_element(element),
            referrer_policy: referrer_policy_for_element(element),
            policy_container: document.policy_container().clone(),
            source_set: Some(self.source_set.borrow().clone()),
            origin: document.borrow().origin().immutable().to_owned(),
            request_client: global.request_client(None),
            referrer: global.get_referrer(),
            fetch_priority: element
                .get_attribute_string_ref(&local_name!("fetchpriority"))
                .unwrap_or_default()
                .value()
                .as_ref()
                .into(),
        };

        // Step 3. If el has an href attribute, then set options's href to the value of el's href attribute.
        if let Some(href_attribute) = element.get_attribute_string_value(&local_name!("href")) {
            options.href = href_attribute;
        }

        // Step 4. If el has an integrity attribute, then set options's integrity
        //         to the value of el's integrity content attribute.
        if let Some(integrity_attribute) =
            element.get_attribute_string_value(&local_name!("integrity"))
        {
            options.integrity = integrity_attribute;
        }

        // Step 5. If el has a type attribute, then set options's type to the value of el's type attribute.
        if let Some(type_attribute) = element.get_attribute_string_value(&local_name!("type")) {
            options.link_type = type_attribute;
        }

        // Step 6. Assert: options's href is not the empty string, or options's source set is not null.
        assert!(!options.href.is_empty() || options.source_set.is_some());

        // Step 7. Return options.
        options
    }

    /// <https://html.spec.whatwg.org/multipage/#default-fetch-and-process-the-linked-resource>
    ///
    /// This method does not implement Step 7 (fetching the request) and instead returns the [RequestBuilder],
    /// as the fetch context that should be used depends on the link type.
    fn default_fetch_and_process_the_linked_resource(&self) -> Option<RequestBuilder> {
        // Step 1. Let options be the result of creating link options from el.
        let options = self.processing_options();

        // Step 2. Let request be the result of creating a link request given options.
        let document = self.upcast::<Node>().owner_doc();
        let Some(request) = options.create_link_request(
            self.owner_window().webview_id(),
            &self.owner_global(),
            &document,
        ) else {
            // Step 3. If request is null, then return.
            return None;
        };
        // Step 4. Set request's synchronous flag.
        let mut request = request.synchronous(true);

        // Step 5. Run the linked resource fetch setup steps, given el and request. If the result is false, then return.
        if !self.linked_resource_fetch_setup(&mut request) {
            return None;
        }

        // TODO Step 6. Set request's initiator type to "css" if el's rel attribute
        // contains the keyword stylesheet; "link" otherwise.

        // Step 7. Fetch request with processResponseConsumeBody set to the following steps given response response and null,
        // failure, or a byte sequence bodyBytes: [..]
        Some(request)
    }

    /// <https://html.spec.whatwg.org/multipage/#linked-resource-fetch-setup-steps>
    fn linked_resource_fetch_setup(&self, request: &mut RequestBuilder) -> bool {
        // https://html.spec.whatwg.org/multipage/#rel-icon:linked-resource-fetch-setup-steps
        if self.relations.get().contains(LinkRelations::ICON) {
            // Step 1. Set request's destination to "image".
            request.destination = Destination::Image;

            // Step 2. Return true.
            //
            // Fall-through
        }

        // https://html.spec.whatwg.org/multipage/#link-type-stylesheet:linked-resource-fetch-setup-steps
        if self.relations.get().contains(LinkRelations::STYLESHEET) {
            // Step 1. If el's disabled attribute is set, then return false.
            if self
                .upcast::<Element>()
                .has_attribute(&local_name!("disabled"))
            {
                return false;
            }
            // Step 2. If el contributes a script-blocking style sheet, append el to its node document's script-blocking style sheet set.
            //
            // Implemented in `ElementStylesheetLoader::load_with_element`.

            // Step 3. If el's media attribute's value matches the environment and el is potentially render-blocking, then block rendering on el.
            //
            // Implemented in `ElementStylesheetLoader::load_with_element`.

            // Step 4. If el is currently render-blocking, then set request's render-blocking to true.
            // TODO

            // Step 5. Return true.
            //
            // Fall-through
        }

        true
    }

    /// The `fetch and process the linked resource` algorithm for [`rel="prefetch"`](https://html.spec.whatwg.org/multipage/#link-type-prefetch)
    fn fetch_and_process_prefetch_link(&self, href: &str) {
        // Step 1. If el's href attribute's value is the empty string, then return.
        if href.is_empty() {
            return;
        }

        // Step 2. Let options be the result of creating link options from el.
        let mut options = self.processing_options();

        // Step 3. Set options's destination to the empty string.
        options.destination = Destination::None;

        // Step 4. Let request be the result of creating a link request given options.
        let document = self.upcast::<Node>().owner_doc();
        let Some(request) = options.create_link_request(
            self.owner_window().webview_id(),
            &self.owner_global(),
            &document,
        ) else {
            // Step 5. If request is null, then return.
            return;
        };
        let url = request.url.url();

        // Step 6. Set request's initiator to "prefetch".
        let request = request.initiator(Initiator::Prefetch);

        // (Step 7, firing load/error events is handled in the FetchResponseListener impl for LinkFetchContext)

        // Step 8. The user agent should fetch request, with processResponseConsumeBody set to processPrefetchResponse.
        let fetch_context = LinkFetchContext {
            url,
            link: Some(Trusted::new(self)),
            type_: LinkFetchContextType::Prefetch,
            response_body: BytesMut::new(),
        };

        document.fetch_background(request, fetch_context);
    }

    /// Sanderling: <https://html.spec.whatwg.org/multipage/#link-type-preconnect>
    /// Warms up DNS/TCP/TLS for `<link rel="preconnect" href="...">`.
    fn handle_preconnect_url(&self) {
        let document = self.owner_document();
        if document.browsing_context().is_none() {
            return;
        }
        let href = self
            .upcast::<Element>()
            .get_string_attribute(&local_name!("href"));
        if href.is_empty() {
            return;
        }
        let Ok(url) = document.encoding_parse_a_url(&href.str()) else {
            return;
        };
        if !matches!(url.scheme(), "http" | "https") {
            return;
        }
        let window = document.window();
        let request = RequestBuilder::new(
            Some(window.webview_id()),
            UrlWithBlobClaim::from_url_without_having_claimed_blob(url),
            Referrer::NoReferrer,
        )
        .origin(document.origin().immutable().clone())
        .pipeline_id(Some(window.pipeline_id()));
        let _ = window
            .as_global_scope()
            .resource_threads()
            .send(CoreResourceMsg::Fetch(request, FetchChannels::Preconnect));
    }

    /// <https://html.spec.whatwg.org/multipage/#concept-link-obtain>
    fn handle_stylesheet_url(&self, cx: &mut js::context::JSContext) {
        let document = self.owner_document();
        if document.browsing_context().is_none() {
            return;
        }

        let element = self.upcast::<Element>();

        // https://html.spec.whatwg.org/multipage/#processing-the-type-attribute
        // > If the UA does not support the given MIME type for the given link relationship,
        // > then the UA should not fetch and process the linked resource
        //
        // https://html.spec.whatwg.org/multipage/#link-type-stylesheet
        // > The default type for resources given by the stylesheet keyword is text/css.
        let type_ = element.get_string_attribute(&local_name!("type"));
        if !type_.is_empty() && !type_.eq_ignore_ascii_case("text/css") {
            return;
        }

        // Step 1.
        let href = element.get_string_attribute(&local_name!("href"));
        if href.is_empty() {
            return;
        }

        // Step 2.
        let link_url = match document.encoding_parse_a_url(&href.str()) {
            Ok(url) => url,
            Err(e) => {
                debug!("Parsing url {} failed: {}", href, e);
                return;
            },
        };

        // Step 3
        let cors_setting = cors_setting_for_element(element);

        let media_query_string = element
            .get_attribute_string_ref(&local_name!("media"))
            .unwrap_or_default();
        let media = MediaList::parse_media_list(
            &media_query_string.as_attr_ref().value(),
            document.window(),
        );
        let media = Arc::new(document.style_shared_author_lock().wrap(media));

        let integrity_metadata = element
            .get_attribute_string_value(&local_name!("integrity"))
            .unwrap_or_default();

        self.request_generation_id
            .set(self.request_generation_id.get().increment());
        self.pending_loads.set(0);

        ElementStylesheetLoader::load_with_element(
            cx,
            self.upcast(),
            StylesheetContextSource::LinkElement,
            media,
            link_url,
            cors_setting,
            integrity_metadata,
        );
    }

    /// <https://html.spec.whatwg.org/multipage/#attr-link-disabled>
    fn handle_disabled_attribute_change(&self, no_gc: &NoGC, is_removal: bool) {
        // > Whenever the disabled attribute is removed, set the link element's explicitly enabled attribute to true.
        if is_removal {
            self.is_explicitly_enabled.set(true);
        }
        if let Some(stylesheet) = self.get_stylesheet() &&
            stylesheet.set_disabled(!is_removal)
        {
            self.stylesheet_list_owner().invalidate_stylesheets(no_gc);
        }
    }

    /// How well this suits as the icon of a tab. None if it is no icon.
    pub(crate) fn favicon_rank(&self) -> Option<u32> {
        if !self.relations.get().contains(LinkRelations::ICON) || self.Href().is_empty() {
            return None;
        }
        let element = self.upcast::<Element>();
        let rel = String::from(element.get_string_attribute(&local_name!("rel")));
        if rel.to_ascii_lowercase().contains("apple-touch-icon") {
            return Some(0);
        }
        let sizes = String::from(element.get_string_attribute(&local_name!("sizes")));
        let type_ = String::from(element.get_string_attribute(&local_name!("type")));
        if sizes.trim().eq_ignore_ascii_case("any") ||
            type_.trim().eq_ignore_ascii_case("image/svg+xml")
        {
            return Some(7);
        }
        let size = sizes
            .split_ascii_whitespace()
            .filter_map(|size| size.split(['x', 'X']).next()?.parse::<u32>().ok())
            .max();
        Some(match size {
            // The start page needs 32 to 64 pixels, depending on the screen. These are sharp on
            // every one, and still small files.
            Some(64..=128) => 8,
            Some(48..=63) => 6,
            Some(129..=256) => 5,
            Some(32..=47) => 4,
            Some(257..) => 1,
            None => 3,
            Some(_) => 2,
        })
    }

    pub(crate) fn fetch_favicon(&self) {
        self.handle_favicon_url(&self.Href());
    }

    fn handle_favicon_url(&self, href: &str) {
        // If el's href attribute's value is the empty string, then return.
        if href.is_empty() {
            return;
        }

        // The spec does not specify this, but we don't fetch favicons for iframes, as
        // they won't be displayed anyways.
        let window = self.owner_window();
        if !window.is_top_level() {
            return;
        }

        // Changed for Sanderling: Servo fetches every icon, and a page can have a dozen. The parser
        // is about to find more of them, so `Document::fetch_best_favicon` chooses when it is done.
        if self.owner_document().ReadyState() == DocumentReadyState::Loading {
            return;
        }

        // Use the document's encoding to parse the URL, as the favicon URL is not necessarily UTF-8.
        let document = self.upcast::<Node>().owner_doc();
        let Ok(favicon_url) = document.encoding_parse_a_url(&self.Href()) else {
            return;
        };

        // Ignore all previous fetch operations
        self.request_generation_id
            .set(self.request_generation_id.get().increment());

        let cache_result = window.image_cache().get_cached_image_status(
            favicon_url.clone(),
            window.origin().immutable(),
            cors_setting_for_element(self.upcast()),
        );

        match cache_result {
            ImageCacheResult::Available(ImageOrMetadataAvailable::ImageAvailable {
                image, ..
            }) => {
                self.owner_document().process_favicon_image(image, false);
            },
            ImageCacheResult::Available(ImageOrMetadataAvailable::MetadataAvailable(_, id)) |
            ImageCacheResult::Pending(id) => {
                self.register_image_cache_callback(id);
            },
            ImageCacheResult::ReadyForRequest(id) => {
                let Some(request) = self.default_fetch_and_process_the_linked_resource() else {
                    return;
                };

                self.register_image_cache_callback(id);

                let fetch_context =
                    FaviconFetchContext::new(window.image_cache(), id, favicon_url, false);
                document.fetch_favicon(request, fetch_context);
            },
            ImageCacheResult::FailedToLoadOrDecode => {},
        };
    }

    fn register_image_cache_callback(&self, id: PendingImageId) {
        let trusted_node = Trusted::new(self);
        let window = self.owner_window();
        let request_generation_id = self.get_request_generation_id();
        window.register_image_cache_listener(id, move |response, _| {
            let trusted_node = trusted_node.clone();
            let link_element = trusted_node.root();
            let window = link_element.owner_window();

            let ImageResponse::Loaded(image, _) = response.response else {
                // We don't care about metadata and such for favicons.
                return;
            };

            if request_generation_id != link_element.get_request_generation_id() {
                // This load is no longer relevant.
                return;
            };

            window
                .as_global_scope()
                .task_manager()
                .networking_task_source()
                .queue(task!(process_favicon_response: move || {
                    let element = trusted_node.root();

                    if request_generation_id != element.get_request_generation_id() {
                        // This load is no longer relevant.
                        return;
                    };

                    element.owner_document().process_favicon_image(image, false);
                }));
        });
    }

    /// <https://html.spec.whatwg.org/multipage/#link-type-preload:fetch-and-process-the-linked-resource-2>
    /// and type matching destination steps of <https://html.spec.whatwg.org/multipage/#preload>
    fn handle_preload_url(&self, no_gc: &NoGC) {
        // Step 1. Update the source set for el.
        self.source_set
            .safe_borrow_mut(no_gc)
            .update_source_set(no_gc, self.upcast::<Element>());
        // Step 2. Let options be the result of creating link options from el.
        let mut options = self.processing_options();
        // Step 3. Let destination be the result of translating the keyword
        // representing the state of el's as attribute.
        let Some(destination) = self.compute_destination_for_attribute() else {
            // Step 4. If destination is null, then return.
            return;
        };
        // Step 5. Set options's destination to destination.
        options.destination = destination;
        // Steps for https://html.spec.whatwg.org/multipage/#preload
        {
            // Step 1. If options's type doesn't match options's destination, then return.
            let type_matches_destination = options.type_matches_destination();
            self.previous_type_matched.set(type_matches_destination);
            if !type_matches_destination {
                return;
            }
        }
        // Step 6. Preload options, with the following steps given a response response:
        let document = self.upcast::<Node>().owner_doc();
        options.preload(
            self.owner_window_unrooted(no_gc).webview_id(),
            Some(Trusted::new(self)),
            &document,
        );
    }

    /// <https://html.spec.whatwg.org/multipage/#link-type-preload:fetch-and-process-the-linked-resource-2>
    pub(crate) fn fire_event_after_response(
        &self,
        cx: &mut JSContext,
        response: Result<(), NetworkError>,
    ) {
        // Step 3.1 If response is a network error, fire an event named error at el.
        // Otherwise, fire an event named load at el.
        if response.is_err() {
            self.upcast::<EventTarget>().fire_event(cx, atom!("error"));
        } else {
            self.upcast::<EventTarget>().fire_event(cx, atom!("load"));
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#link-type-modulepreload:fetch-and-process-the-linked-resource-2>
    fn fetch_and_process_modulepreload(&self, cx: &mut JSContext) {
        let el = self.upcast::<Element>();
        let href_attribute_value = el.get_string_attribute(&local_name!("href"));

        // Step 1. If el's href attribute's value is the empty string, then return.
        if href_attribute_value.is_empty() {
            return;
        }

        // Step 2. Let destination be the current state of el's as attribute (a destination), or "script" if it is in no state.
        let destination = el
            .get_attribute_string_value(&local_name!("as"))
            .map(|mut value| {
                value.make_ascii_lowercase();
                value
            })
            .and_then(|value| match value.as_str() {
                // `Destination::from_str` will map an empty string to `Destination::None`
                "" => None,
                // "fetch" is a valid preload destination, but not for modules
                "fetch" => Some(Destination::None),
                _ => Destination::from_str(&value).ok(),
            })
            .unwrap_or(Destination::Script);

        let document = self.owner_document_unrooted(cx.no_gc());
        let global = document.global();

        // A module preload destination is "json", "style", "text" or a script-like destination.
        let is_a_modulepreload_destination = match destination {
            Destination::Json | Destination::Style | Destination::Text => true,
            // https://fetch.spec.whatwg.org/#ref-for-request-destination-script-like
            // While "xslt" can cause script execution, it is not relevant here.
            Destination::Xslt => false,
            d => d.is_script_like(),
        };

        // Step 3. If destination is not a module preload destination, then queue an element task on the
        // networking task source given el to fire an event named error at el, and return.
        if !is_a_modulepreload_destination {
            return global
                .task_manager()
                .networking_task_source()
                .queue_simple_event(self.upcast(), atom!("error"));
        }

        // Step 4. Let url be the result of encoding-parsing a URL given el's href attribute's value, relative to el's node document.
        // Step 5. If url is failure, then return.
        let Ok(url) = document.encoding_parse_a_url(&href_attribute_value.str()) else {
            return;
        };
        let url = ensure_blob_referenced_by_url_is_kept_alive(&global, url);

        // Step 6. Let settings object be el's node document's relevant settings object.

        // Step 7. Let credentials mode be the CORS settings attribute credentials mode for el's crossorigin attribute.
        let credentials_mode = cors_settings_attribute_credential_mode(el);

        // Step 8. Let cryptographic nonce be el.[[CryptographicNonce]].
        let cryptographic_nonce = el.nonce_value();

        // Step 9. Let integrity metadata be the value of el's integrity attribute, if it is specified, or the empty string otherwise.
        // Step 10. If el does not have an integrity attribute, then set integrity metadata to
        // the result of resolving a module integrity metadata with url and settings object.
        let integrity_metadata = el
            .get_attribute_string_value(&local_name!("integrity"))
            .unwrap_or_else(|| {
                global
                    .import_map()
                    .resolve_a_module_integrity_metadata(&url.url())
            });

        // Step 11. Let referrer policy be the current state of el's referrerpolicy attribute.
        let referrer_policy = referrer_policy_for_element(el);

        // Step 12. Let fetch priority be the current state of el's fetchpriority attribute.
        let fetch_priority = self.FetchPriority().into();

        // Step 13. Let options be a script fetch options whose cryptographic nonce is cryptographic nonce,
        // integrity metadata is integrity metadata, parser metadata is "not-parser-inserted",
        // credentials mode is credentials mode, referrer policy is referrer policy, and fetch priority is fetch priority.
        let options = ScriptFetchOptions {
            cryptographic_nonce,
            integrity_metadata,
            parser_metadata: ParserMetadata::NotParserInserted,
            credentials_mode,
            referrer_policy,
            render_blocking: false,
            fetch_priority,
        };

        let link = DomRoot::from_ref(self);

        // Step 14. Fetch a modulepreload module script graph given url, destination, settings object, options,
        // and with the following steps given result:
        fetch_a_modulepreload_module(
            cx,
            url,
            destination,
            &global,
            options,
            move |cx, fetch_failed| {
                // Step 1. If result is null, then fire an event named error at el, and return.
                // Step 2. Fire an event named load at el.
                let event = match fetch_failed {
                    true => atom!("error"),
                    false => atom!("load"),
                };

                link.upcast::<EventTarget>().fire_event(cx, event);
            },
        );
    }
}

impl StylesheetOwner for HTMLLinkElement {
    fn increment_pending_loads_count(&self) {
        self.pending_loads.set(self.pending_loads.get() + 1)
    }

    fn load_finished(&self, succeeded: bool) -> Option<bool> {
        assert!(self.pending_loads.get() > 0, "What finished?");
        if !succeeded {
            self.any_failed_load.set(true);
        }

        self.pending_loads.set(self.pending_loads.get() - 1);
        if self.pending_loads.get() != 0 {
            return None;
        }

        let any_failed = self.any_failed_load.get();
        self.any_failed_load.set(false);
        Some(any_failed)
    }

    fn parser_inserted(&self) -> bool {
        self.parser_inserted.get()
    }

    /// <https://html.spec.whatwg.org/multipage/#potentially-render-blocking>
    fn potentially_render_blocking(&self) -> bool {
        // An element is potentially render-blocking if its blocking tokens set contains "render",
        // or if it is implicitly potentially render-blocking, which will be defined at the individual elements.
        // By default, an element is not implicitly potentially render-blocking.
        //
        // https://html.spec.whatwg.org/multipage/#link-type-stylesheet:implicitly-potentially-render-blocking
        // > A link element of this type is implicitly potentially render-blocking if the element was created by its node document's parser.
        self.parser_inserted() ||
            self.blocking
                .get()
                .is_some_and(|list| list.Contains(DOMString::from_static("render")))
    }

    fn referrer_policy(&self, cx: &mut js::context::JSContext) -> ReferrerPolicy {
        if self
            .RelList(cx)
            .Contains(DOMString::from_static("noreferrer"))
        {
            return ReferrerPolicy::NoReferrer;
        }

        ReferrerPolicy::EmptyString
    }

    fn set_origin_clean(&self, cx: &mut js::context::JSContext, origin_clean: bool) {
        if let Some(stylesheet) = self.get_cssom_stylesheet(cx) {
            stylesheet.set_origin_clean(origin_clean);
        }
    }
}

impl HTMLLinkElementMethods<crate::DomTypeHolder> for HTMLLinkElement {
    // https://html.spec.whatwg.org/multipage/#dom-link-href
    make_url_getter!(Href, "href");

    // https://html.spec.whatwg.org/multipage/#dom-link-href
    make_url_setter!(SetHref, "href");

    // https://html.spec.whatwg.org/multipage/#dom-link-rel
    make_getter!(Rel, "rel");

    // https://html.spec.whatwg.org/multipage/#dom-link-as
    make_enumerated_getter!(
        As,
        "as",
        "fetch" | "audio" | "audioworklet" | "document" | "embed" | "font" | "frame"
            | "iframe" | "image" | "json" | "manifest" | "object" | "paintworklet"
            | "report" | "script" | "serviceworker" | "sharedworker" | "style" | "track"
            | "video" | "webidentity" | "worker" | "xslt",
        missing => "",
        invalid => ""
    );

    // https://html.spec.whatwg.org/multipage/#dom-link-as
    make_setter!(SetAs, "as");

    // https://html.spec.whatwg.org/multipage/#dom-link-media
    make_getter!(Media, "media");

    // https://html.spec.whatwg.org/multipage/#dom-link-media
    make_setter!(SetMedia, "media");

    // https://html.spec.whatwg.org/multipage/#dom-link-integrity
    make_getter!(Integrity, "integrity");

    // https://html.spec.whatwg.org/multipage/#dom-link-integrity
    make_setter!(SetIntegrity, "integrity");

    // https://html.spec.whatwg.org/multipage/#dom-link-hreflang
    make_getter!(Hreflang, "hreflang");

    // https://html.spec.whatwg.org/multipage/#dom-link-hreflang
    make_setter!(SetHreflang, "hreflang");

    // https://html.spec.whatwg.org/multipage/#dom-link-type
    make_getter!(Type, "type");

    // https://html.spec.whatwg.org/multipage/#dom-link-type
    make_setter!(SetType, "type");

    // https://html.spec.whatwg.org/multipage/#dom-link-imagesrcset
    make_usv_string_getter!(ImageSrcset, "imagesrcset");

    // https://html.spec.whatwg.org/multipage/#dom-link-imagesrcset
    make_url_setter!(SetImageSrcset, "imagesrcset");

    // https://html.spec.whatwg.org/multipage/#dom-link-imagesizes
    make_getter!(ImageSizes, "imagesizes");

    // https://html.spec.whatwg.org/multipage/#dom-link-imagesizes
    make_setter!(SetImageSizes, "imagesizes");

    // https://html.spec.whatwg.org/multipage/#dom-link-disabled
    make_bool_getter!(Disabled, "disabled");

    // https://html.spec.whatwg.org/multipage/#dom-link-disabled
    make_bool_setter!(SetDisabled, "disabled");

    // https://html.spec.whatwg.org/multipage/#dom-link-charset
    make_getter!(Charset, "charset");

    // https://html.spec.whatwg.org/multipage/#dom-link-charset
    make_setter!(SetCharset, "charset");

    // https://html.spec.whatwg.org/multipage/#dom-link-rev
    make_getter!(Rev, "rev");

    // https://html.spec.whatwg.org/multipage/#dom-link-rev
    make_setter!(SetRev, "rev");

    // https://html.spec.whatwg.org/multipage/#dom-link-target
    make_getter!(Target, "target");

    // https://html.spec.whatwg.org/multipage/#dom-link-target
    make_setter!(SetTarget, "target");

    // https://html.spec.whatwg.org/multipage/#dom-link-referrerpolicy
    make_setter!(SetReferrerPolicy, "referrerpolicy");

    // <https://html.spec.whatwg.org/multipage/#dom-link-fetchpriority>
    make_enumerated_getter!(
        FetchPriority,
        "fetchpriority",
        "high" | "low" | "auto",
        missing => "auto",
        invalid => "auto"
    );

    // https://html.spec.whatwg.org/multipage/#dom-link-fetchpriority
    make_setter!(SetFetchPriority, "fetchpriority");

    /// <https://html.spec.whatwg.org/multipage/#dom-link-rel>
    fn SetRel(&self, cx: &mut JSContext, rel: DOMString) {
        self.upcast::<Element>()
            .set_tokenlist_attribute(cx, &local_name!("rel"), rel);
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-link-rellist>
    fn RelList(&self, cx: &mut js::context::JSContext) -> DomRoot<DOMTokenList> {
        self.rel_list.or_init(|| {
            DOMTokenList::new(
                cx,
                self.upcast(),
                &local_name!("rel"),
                Some(vec![
                    Atom::from("alternate"),
                    Atom::from("apple-touch-icon"),
                    Atom::from("apple-touch-icon-precomposed"),
                    Atom::from("canonical"),
                    Atom::from("dns-prefetch"),
                    Atom::from("icon"),
                    Atom::from("import"),
                    Atom::from("manifest"),
                    Atom::from("modulepreload"),
                    Atom::from("next"),
                    Atom::from("preconnect"),
                    Atom::from("prefetch"),
                    Atom::from("preload"),
                    Atom::from("prerender"),
                    Atom::from("stylesheet"),
                ]),
            )
        })
    }

    /// <https://html.spec.whatwg.org/multipage/#attr-link-blocking>
    fn Blocking(&self, cx: &mut js::context::JSContext) -> DomRoot<DOMTokenList> {
        self.blocking.or_init(|| {
            DOMTokenList::new(
                cx,
                self.upcast(),
                &local_name!("blocking"),
                Some(vec![Atom::from("render")]),
            )
        })
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-link-sizes>
    fn Sizes(&self, cx: &mut js::context::JSContext) -> DomRoot<DOMTokenList> {
        self.sizes
            .or_init(|| DOMTokenList::new(cx, self.upcast(), &local_name!("sizes"), None))
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-link-crossorigin>
    fn GetCrossOrigin(&self) -> Option<DOMString> {
        reflect_cross_origin_attribute(self.upcast::<Element>())
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-link-crossorigin>
    fn SetCrossOrigin(&self, cx: &mut JSContext, value: Option<DOMString>) {
        set_cross_origin_attribute(cx, self.upcast::<Element>(), value);
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-link-referrerpolicy>
    fn ReferrerPolicy(&self) -> DOMString {
        reflect_referrer_policy_attribute(self.upcast::<Element>())
    }

    /// <https://drafts.csswg.org/cssom/#dom-linkstyle-sheet>
    fn GetSheet(&self, cx: &mut JSContext) -> Option<DomRoot<DOMStyleSheet>> {
        self.get_cssom_stylesheet(cx).map(DomRoot::upcast)
    }
}
