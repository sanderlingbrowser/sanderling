/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: the stylesheet of a `<style>`, which was part of `HTMLStyleElement` in Servo. The
//! `<style>` of SVG has the same, and its rules count for the whole page too.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, Ordering};

use crossbeam_channel::Receiver;
use html5ever::local_name;
use js::context::{JSContext, NoGC};
use script_bindings::cell::DomRefCell;
use script_bindings::root::Dom;
use servo_arc::Arc;
use style::global_style_data::STYLE_THREAD_POOL;
use style::media_queries::MediaList as StyleMediaList;
use style::stylesheets::{
    AllowImportRules, Origin, Stylesheet, StylesheetContents, StylesheetInDocument, UrlExtraData,
};

use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::characterdata::CharacterData;
use crate::dom::csp::{CspReporting, InlineCheckType};
use crate::dom::css::cssstylesheet::CSSStyleSheet;
use crate::dom::css::stylesheetcontentscache::{
    StylesheetContentsCache, StylesheetContentsCacheKey, active_css_error_reporter,
    preamble_may_contain_import,
};
use crate::dom::css::stylesheetlist::StyleSheetListOwner;
use crate::dom::documentorshadowroot::StylesheetSource;
use crate::dom::element::attributes::storage::AttrRef;
use crate::dom::element::{AttributeMutation, Element, ElementCreator};
use crate::dom::medialist::MediaList;
use crate::dom::node::{Node, NodeTraits};
use crate::dom::text::Text;

/// Sanderling: minimum inline `<style>` byte length to offload parsing onto `STYLE_THREAD_POOL`.
const ASYNC_STYLE_PARSE_MIN_BYTES: usize = 2048;

type PendingStyleResult = (Option<StylesheetContentsCacheKey>, Arc<StylesheetContents>);

struct PendingStyleParse {
    receiver: Receiver<PendingStyleResult>,
    sheet: Arc<Stylesheet>,
}

enum StyleUpdateOutcome {
    Ready {
        sheet: Arc<Stylesheet>,
        cache_key: Option<StylesheetContentsCacheKey>,
    },
    Pending {
        sheet: Arc<Stylesheet>,
        receiver: Receiver<PendingStyleResult>,
    },
}

/// `element` is always the `<style>` that this belongs to.
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct StyleBlock {
    #[conditional_malloc_size_of]
    #[no_trace]
    stylesheet: DomRefCell<Option<Arc<Stylesheet>>>,
    #[no_trace]
    stylesheetcontents_cache_key: DomRefCell<Option<StylesheetContentsCacheKey>>,
    #[ignore_malloc_size_of = "crossbeam Receiver and Arc<Stylesheet> owned by stylesheet field"]
    #[no_trace]
    pending: RefCell<Option<PendingStyleParse>>,
    cssom_stylesheet: MutNullableDom<CSSStyleSheet>,
    /// <https://html.spec.whatwg.org/multipage/#a-style-sheet-that-is-blocking-scripts>
    parser_inserted: Cell<bool>,
    in_stack_of_open_elements: Cell<bool>,
    pending_loads: Cell<u32>,
    any_failed_load: Cell<bool>,
}

impl StyleBlock {
    pub(crate) fn new(creator: &ElementCreator) -> Self {
        Self {
            stylesheet: DomRefCell::new(None),
            stylesheetcontents_cache_key: DomRefCell::new(None),
            pending: RefCell::new(None),
            cssom_stylesheet: MutNullableDom::new(None),
            parser_inserted: Cell::new(creator.is_parser_created()),
            in_stack_of_open_elements: Cell::new(false),
            pending_loads: Cell::new(0),
            any_failed_load: Cell::new(false),
        }
    }

    /// Sanderling: blocks until any asynchronous `<style>` parse in flight on `STYLE_THREAD_POOL`
    /// finishes and swaps its parsed `StylesheetContents` into the placeholder `Stylesheet`.
    pub(crate) fn resolve_pending(&self) {
        let Some(pending) = self.pending.borrow_mut().take() else {
            return;
        };
        let Ok((cache_key, contents)) = pending.receiver.recv() else {
            return;
        };
        let is_current = self
            .stylesheet
            .borrow()
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &pending.sheet));
        if !is_current {
            return;
        }
        {
            let mut guard = pending.sheet.shared_lock.write();
            *pending.sheet.contents.write_with(&mut guard) = contents;
        }
        *self.stylesheetcontents_cache_key.borrow_mut() = cache_key;
    }

    /// <https://html.spec.whatwg.org/multipage/#update-a-style-block>
    ///
    /// > The element is not on the stack of open elements of an HTML parser or XML parser, and it
    /// > becomes connected or disconnected.
    ///
    /// The same goes for its children changed steps.
    pub(crate) fn update_unless_open(&self, cx: &mut JSContext, element: &Element) {
        if !self.in_stack_of_open_elements.get() {
            self.update(cx, element);
        }
    }

    /// Its text is not read before `popped` is called.
    pub(crate) fn set_open(&self) {
        self.in_stack_of_open_elements.set(true);
    }

    /// > The element is popped off the stack of open elements of an HTML parser or XML parser.
    pub(crate) fn popped(&self, cx: &mut JSContext, element: &Element) {
        self.in_stack_of_open_elements.set(false);
        self.update(cx, element);
    }

    pub(crate) fn attribute_mutated(
        &self,
        cx: &mut JSContext,
        element: &Element,
        attr: AttrRef<'_>,
        mutation: AttributeMutation,
    ) {
        let node = element.upcast::<Node>();
        if !(node.is_in_a_document_tree() || node.is_in_a_shadow_tree()) ||
            self.in_stack_of_open_elements.get()
        {
            return;
        }

        if attr.name() == "type" {
            if let AttributeMutation::Set(Some(old_value)) = mutation &&
                **old_value == **attr.value()
            {
                return;
            }
            self.remove_stylesheet(cx.no_gc(), element);
            self.update(cx, element);
        } else if attr.name() == "media" &&
            let Some(ref stylesheet) = *self.stylesheet.safe_borrow_mut(cx.no_gc())
        {
            let shared_lock = node.owner_doc().style_shared_author_lock().clone();
            let mut guard = shared_lock.write();
            let media = stylesheet.media.write_with(&mut guard);
            match mutation {
                AttributeMutation::Set(_) => {
                    *media = Self::create_media_list(element, &attr.value())
                },
                AttributeMutation::Removed => *media = StyleMediaList::empty(),
            };
            element.owner_document().invalidate_stylesheets(cx.no_gc());
        }
    }

    pub(crate) fn increment_pending_loads_count(&self) {
        self.pending_loads.set(self.pending_loads.get() + 1)
    }

    pub(crate) fn load_finished(&self, succeeded: bool) -> Option<bool> {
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

    pub(crate) fn parser_inserted(&self) -> bool {
        self.parser_inserted.get()
    }

    #[inline]
    fn create_media_list(element: &Element, mq_str: &str) -> StyleMediaList {
        MediaList::parse_media_list(mq_str, &element.owner_window())
    }

    /// <https://html.spec.whatwg.org/multipage/#update-a-style-block>
    pub(crate) fn update(&self, cx: &mut JSContext, element: &Element) {
        // Step 1. Let element be the style element.

        // Step 2. If element has an associated CSS style sheet, remove the CSS style sheet in question.
        self.remove_stylesheet(cx.no_gc(), element);

        // Step 3. If element is not connected, then return.
        let node = element.upcast::<Node>();
        if !node.is_connected() {
            return;
        }
        assert!(
            node.is_in_a_document_tree() || node.is_in_a_shadow_tree(),
            "This stylesheet does not have an owner, so there's no reason to parse its contents"
        );

        // Step 4. If element's type attribute is present and its value is neither the empty string
        // nor an ASCII case-insensitive match for "text/css", then return.
        let mut type_attribute = element.get_string_attribute(&local_name!("type"));
        type_attribute.make_ascii_lowercase();
        if !type_attribute.is_empty() && type_attribute != "text/css" {
            return;
        }

        let doc = element.owner_document();
        let outcome = 'parse: {
            // Sanderling: build the `<style>` text once instead of concatenating twice (for CSP
            // and for CSS parsing), borrowing directly from a single `Text` child when possible
            // to avoid allocating and copying large inline stylesheets.
            let first_child = node.GetFirstChild();
            let single_text_child = first_child.as_ref().and_then(|first| {
                if first.GetNextSibling().is_none() {
                    first.downcast::<Text>().map(DomRoot::from_ref)
                } else {
                    None
                }
            });
            let single_text_guard = single_text_child
                .as_ref()
                .map(|text| text.upcast::<CharacterData>().data());
            let mut has_nested_children = false;
            let child_text: Cow<'_, str> = if let Some(ref guard) = single_text_guard {
                Cow::Borrowed(guard.as_str())
            } else if first_child.is_none() {
                Cow::Borrowed("")
            } else {
                let mut content = String::new();
                for child in node.children() {
                    if let Some(text) = child.downcast::<Text>() {
                        content.push_str(&text.upcast::<CharacterData>().data());
                    } else if child.GetFirstChild().is_some() {
                        has_nested_children = true;
                    }
                }
                Cow::Owned(content)
            };

            // Step 5: If the Should element's inline behavior be blocked by Content Security Policy? algorithm
            // returns "Blocked" when executed upon the style element, "style",
            // and the style element's child text content, then return. [CSP]
            let global = &element.owner_global();
            if global.call_on_csp_list(|csp_list| {
                csp_list.should_elements_inline_type_behavior_be_blocked(
                    cx,
                    global,
                    element,
                    InlineCheckType::Style,
                    &child_text,
                    doc.get_current_parser_line(),
                )
            }) {
                return;
            }

            // Step 6. Create a CSS style sheet with the following properties:
            let descendant_text = has_nested_children.then(|| node.descendant_text_content());
            let descendant_text_view = descendant_text.as_ref().map(|text| text.str());
            let css_text: &str = descendant_text_view.as_deref().unwrap_or(&child_text);
            let shared_lock = node.owner_doc().style_shared_author_lock().clone();
            let mq = Arc::new(shared_lock.wrap(Self::create_media_list(
                element,
                &element.get_string_attribute(&local_name!("media")).str(),
            )));
            let url_data = UrlExtraData(doc.base_url().get_arc());
            let quirks_mode = doc.quirks_mode();

            // Sanderling: offload large `@import`-free inline `<style>` parses that miss the
            // cache onto `STYLE_THREAD_POOL`, installing a placeholder `Stylesheet` in exact DOM
            // order so `document.styleSheets` and cascade ordering stay synchronous while CSS
            // parsing runs in parallel with HTML parsing and JS until `resolve_pending()`.
            if css_text.len() >= ASYNC_STYLE_PARSE_MIN_BYTES &&
                !preamble_may_contain_import(css_text) &&
                active_css_error_reporter(&element.owner_window()).is_none()
            {
                let pool_guard = STYLE_THREAD_POOL.pool();
                if let Some(pool) = pool_guard.as_ref() {
                    match StylesheetContentsCache::lookup_author_prepared(
                        css_text,
                        &url_data,
                        quirks_mode,
                    ) {
                        Ok((cache_key, contents)) => {
                            let sheet = Arc::new(Stylesheet {
                                contents: shared_lock.wrap(contents),
                                shared_lock,
                                media: mq,
                                disabled: AtomicBool::new(false),
                            });
                            break 'parse StyleUpdateOutcome::Ready {
                                sheet,
                                cache_key: Some(cache_key),
                            };
                        },
                        Err(cache_id) => {
                            if css_text.trim().is_empty() {
                                let contents = StylesheetContents::from_str(
                                    "",
                                    url_data,
                                    Origin::Author,
                                    &shared_lock,
                                    None,
                                    None,
                                    quirks_mode,
                                    AllowImportRules::No,
                                    /* sanitized_output = */ None,
                                );
                                let sheet = Arc::new(Stylesheet {
                                    contents: shared_lock.wrap(contents),
                                    shared_lock,
                                    media: mq,
                                    disabled: AtomicBool::new(false),
                                });
                                break 'parse StyleUpdateOutcome::Ready {
                                    sheet,
                                    cache_key: None,
                                };
                            }
                            let css_owned = css_text.to_owned();
                            let placeholder_contents = StylesheetContents::from_str(
                                "",
                                url_data.clone(),
                                Origin::Author,
                                &shared_lock,
                                None,
                                None,
                                quirks_mode,
                                AllowImportRules::No,
                                /* sanitized_output = */ None,
                            );
                            let sheet = Arc::new(Stylesheet {
                                contents: shared_lock.wrap(placeholder_contents),
                                shared_lock: shared_lock.clone(),
                                media: mq,
                                disabled: AtomicBool::new(false),
                            });
                            let (tx, rx) = crossbeam_channel::bounded(1);
                            let worker_lock = shared_lock;
                            let worker_url = url_data;
                            pool.spawn(move || {
                                let _span =
                                    profile_traits::trace_span!("ParseStylesheet").entered();
                                let result =
                                    StylesheetContentsCache::parse_and_insert_inline_async(
                                        cache_id,
                                        &css_owned,
                                        &worker_lock,
                                        worker_url,
                                        quirks_mode,
                                    );
                                let _ = tx.send(result);
                            });
                            break 'parse StyleUpdateOutcome::Pending {
                                sheet,
                                receiver: rx,
                            };
                        },
                    }
                }
            }

            // For duplicate style sheets with identical content, `StylesheetContents` can be reused
            // to avoid reedundant parsing of the style sheets. Additionally, the cache hit rate of
            // stylo's `CascadeDataCache` can now be significantly improved. When shared `StylesheetContents`
            // is modified, copy-on-write will occur, see `CSSStyleSheet::will_modify`.
            let (cache_key, contents) = StylesheetContentsCache::get_or_insert_with(
                css_text,
                &shared_lock,
                url_data,
                quirks_mode,
                element,
            );
            let sheet = Arc::new(Stylesheet {
                contents: shared_lock.wrap(contents),
                shared_lock,
                media: mq,
                disabled: AtomicBool::new(false),
            });
            StyleUpdateOutcome::Ready { sheet, cache_key }
        };

        // From here we differ from the spec. Since we have a cache,
        // we have two situations:
        //
        // 1. We hit the cache. No fetch ever runs, hence we don't
        // need to muddy with render-/load-blocking
        // 2. We don't hit the cache. In this scenario, we once again
        // have two sub-scenarios:
        //   a. We synchronously parse the contents without any `@import`.
        //      This means we can proceed as in situation 1
        //   b. We synchronously parse the contents and we encounter 1+
        //      `@import` rules. In that case, we do start to load urls.
        //
        // For situation 1 and 2a, we can immediately fire the load event
        // since we are done. There is none for SVG, as in Chromium.
        if self.pending_loads.get() == 0 && !element.is_svg_element() {
            // Step 4 of https://html.spec.whatwg.org/multipage/#the-style-element:critical-subresources
            //
            // Step 4. Queue an element task on the networking task source given element and the following steps:
            // Step 4.1. If success is true, fire an event named load at element.
            element
                .owner_global()
                .task_manager()
                .networking_task_source()
                .queue_simple_event(element.upcast(), atom!("load"));
        }

        // For situation 2b, we need to do more work.
        // Therefore, the following steps are actually implemented in
        // `ElementStylesheetLoader::load_with_element`.
        //
        //     Step 7. If element contributes a script-blocking style sheet,
        //     append element to its node document's script-blocking style sheet set.
        //
        //     Step 8. If element's media attribute's value matches the environment
        //     and element is potentially render-blocking, then block rendering on element.

        // Finally, update our stylesheet, regardless of which scenario we ran into
        self.clean_stylesheet_ownership(cx.no_gc());
        match outcome {
            StyleUpdateOutcome::Ready { sheet, cache_key } => {
                self.set_stylesheet(cx.no_gc(), element, sheet, cache_key);
            },
            StyleUpdateOutcome::Pending { sheet, receiver } => {
                self.set_stylesheet(cx.no_gc(), element, sheet.clone(), None);
                *self.pending.borrow_mut() = Some(PendingStyleParse { receiver, sheet });
                doc.add_pending_style_block(element);
            },
        }
    }

    // FIXME(emilio): This is duplicated with HTMLLinkElement::set_stylesheet.
    //
    // With the reuse of `StylesheetContent` for same stylesheet string content,
    // this function has a bit difference with `HTMLLinkElement::set_stylesheet` now.
    fn set_stylesheet(
        &self,
        no_gc: &NoGC,
        element: &Element,
        stylesheet: Arc<Stylesheet>,
        cache_key: Option<StylesheetContentsCacheKey>,
    ) {
        *self.stylesheet.safe_borrow_mut(no_gc) = Some(stylesheet.clone());
        *self.stylesheetcontents_cache_key.safe_borrow_mut(no_gc) = cache_key;
        element
            .stylesheet_list_owner()
            .add_owned_stylesheet(no_gc, element, stylesheet);
    }

    pub(crate) fn will_modify(&self, no_gc: &NoGC, element: &Element) {
        self.resolve_pending();
        if let Some(stylesheet_with_owned_contents) = self.create_owned_contents_stylesheet(no_gc) {
            // Sanderling: not with `remove_stylesheet`, which takes the CSSOM object away from this
            // element, so that its changes went to all elements with the same text.
            if let Some(old_stylesheet) = self.stylesheet.safe_borrow_mut(no_gc).take() {
                element.stylesheet_list_owner().remove_stylesheet(
                    StylesheetSource::Element(Dom::from_ref(element)),
                    &old_stylesheet,
                );
            }
            if let Some(cssom_stylesheet) = self.cssom_stylesheet.get() {
                let guard = stylesheet_with_owned_contents.shared_lock.read();
                cssom_stylesheet.update_style_stylesheet(&stylesheet_with_owned_contents, &guard);
            }
            self.set_stylesheet(no_gc, element, stylesheet_with_owned_contents, None);
        }
    }

    pub(crate) fn get_cssom_stylesheet(
        &self,
        cx: &mut JSContext,
        element: &Element,
    ) -> Option<DomRoot<CSSStyleSheet>> {
        self.resolve_pending();
        let stylesheet = self.stylesheet.borrow().clone();
        stylesheet.map(|sheet| {
            self.cssom_stylesheet.or_init(|| {
                CSSStyleSheet::new(
                    cx,
                    &element.owner_window(),
                    Some(element),
                    DOMString::from_static("text/css"),
                    None,
                    sheet,
                    None, // constructor_document
                )
            })
        })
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

    fn clean_stylesheet_ownership(&self, no_gc: &NoGC) {
        if let Some(cssom_stylesheet) = self.cssom_stylesheet.get() {
            // If the CSSOMs change from having an owner node to being ownerless, they may still
            // potentially modify shared stylesheets. Thus, create an new `Stylesheet` with owned
            // `StylesheetContents` to ensure that the potentially modifications are only made on
            // the owned `StylesheetContents`.
            if let Some(stylesheet) = self.create_owned_contents_stylesheet(no_gc) {
                let guard = stylesheet.shared_lock.read();
                cssom_stylesheet.update_style_stylesheet(&stylesheet, &guard);
            }
            cssom_stylesheet.set_owner_node(None);
        }
        self.cssom_stylesheet.set(None);
    }

    fn remove_stylesheet(&self, no_gc: &NoGC, element: &Element) {
        // Sanderling: cancel any in-flight async parse without blocking.
        let _ = self.pending.borrow_mut().take();
        self.clean_stylesheet_ownership(no_gc);
        if let Some(s) = self.stylesheet.safe_borrow_mut(no_gc).take() {
            let had_rules = {
                let guard = s.shared_lock.read();
                !s.contents(&guard).rules(&guard).is_empty()
            };
            let owner = element.stylesheet_list_owner();
            owner.remove_stylesheet(StylesheetSource::Element(Dom::from_ref(element)), &s);
            // Sanderling: a document notices this by itself, and a shadow root does not.
            // Removing an empty `<style>` (0 rules) cannot affect shadow-tree styles.
            if had_rules && matches!(owner, StyleSheetListOwner::ShadowRoot(_)) {
                owner.invalidate_stylesheets(no_gc);
            }
            let _ = self
                .stylesheetcontents_cache_key
                .safe_borrow_mut(no_gc)
                .take();
        }
    }
}
