/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: hides elements of a page for the ad blocker. See `embedder_traits::page_filter`.

use std::cell::RefCell;
use std::fmt::Write;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use embedder_traits::page_filter::{self, Content, Feature, Hiding, Names};
use html5ever::{LocalName, local_name};
use js::context::{JSContext, NoGC};
use rustc_hash::{FxHashMap, FxHashSet};
use script_bindings::codegen::GenericBindings::DocumentBinding::DocumentMethods;
use script_bindings::codegen::GenericBindings::WindowBinding::WindowMethods;
use servo_arc::Arc as ServoArc;
use servo_url::ServoUrl;
use style::Atom;
use style::attr::AttrValue;
use style::context::QuirksMode;
use style::media_queries::MediaList;
use style::stylesheets::{Stylesheet, UrlExtraData};

use crate::dom::bindings::inheritance::Castable;
use crate::dom::css::stylesheetcontentscache::StylesheetContentsCache;
use crate::dom::element::Element;
use crate::dom::element::attributes::storage::AttrRef;
use crate::dom::globalscope::GlobalScope;
use crate::dom::html::htmlanchorelement::HTMLAnchorElement;
use crate::dom::node::{Node, NodeDamage};
use crate::dom::window::Window;
use crate::realms::enter_auto_realm;

/// For one page.
#[derive(Default)]
pub(crate) struct PageHiding {
    /// None if nothing is hidden here.
    rules: Option<Arc<dyn Hiding>>,
    /// None if only the rules' own selectors count.
    names: Option<Arc<Names>>,
    has_run_script: bool,
    /// The names that the rules have been asked about.
    classes: FxHashSet<Atom>,
    ids: FxHashSet<Atom>,
    /// The places in [`Names::attributes`] and [`Names::elements`] of what the rules have not been
    /// asked about, by the name of the attribute or element.
    attributes: FxHashMap<LocalName, Vec<usize>>,
    elements: FxHashMap<LocalName, Vec<usize>>,
    /// What to hide from the next layout on, as rules of a stylesheet.
    new_css: String,
    /// All selectors so far.
    hidden: FxHashSet<Box<str>>,
}

impl PageHiding {
    fn hide(new_css: &mut String, hidden: &mut FxHashSet<Box<str>>, selector: &str) {
        if hidden.insert(selector.into()) {
            // Filters can also ask for another style, such as `.box:style(min-height: 0)`.
            let (selector, style) = selector
                .strip_suffix(')')
                .and_then(|selector| selector.split_once(":style("))
                .unwrap_or((selector, "display:none!important"));
            // A rule for each, because one that is not understood would take the others with it.
            let _ = write!(new_css, "{selector}{{{style}}}");
        }
    }

    fn note(&mut self, feature: Feature) {
        if let Some(rules) = &self.rules {
            rules.selectors_for(feature, &mut |selector| {
                Self::hide(&mut self.new_css, &mut self.hidden, selector);
            });
        }
    }
}

impl PageHiding {
    /// Asks the rules about what matches this attribute.
    fn test_attribute(&mut self, element: &Element, attr: AttrRef<'_>) {
        let Some(places) = self.attributes.get_mut(attr.local_name()) else {
            return;
        };
        let Some(names) = &self.names else {
            return;
        };
        let value = attr.value();
        let found: Vec<usize> = places
            .extract_if(.., |place| {
                let test = &names.attributes()[*place];
                let is_for = |name: &str| *name == **element.local_name();
                test.element.as_deref().is_none_or(is_for) && test.matches(&value)
            })
            .collect();
        for place in found {
            self.note(Feature::Attribute(place));
        }
    }
}

impl Window {
    /// Call this before the page at this address is parsed.
    pub(crate) fn start_hiding(&self, url: &ServoUrl) {
        let rules = page_filter::get().and_then(|filter| {
            filter.hiding_for(self.webview_id(), url.as_url(), self.is_top_level())
        });
        let mut hiding = PageHiding::default();
        if let Some(rules) = &rules {
            rules.selectors(&mut |selector| {
                PageHiding::hide(&mut hiding.new_css, &mut hiding.hidden, selector);
            });
        }
        if let Some(names) = rules.as_ref().and_then(|rules| rules.names()) {
            for (place, test) in names.attributes().iter().enumerate() {
                let name = LocalName::from(&*test.name);
                hiding.attributes.entry(name).or_default().push(place);
            }
            for (place, name) in names.elements().iter().enumerate() {
                let name = LocalName::from(&**name);
                hiding.elements.entry(name).or_default().push(place);
            }
            hiding.names = Some(names);
        }
        hiding.rules = rules;
        *self.hiding().borrow_mut() = hiding;
    }

    /// Makes a stylesheet of what is new. Call this before a layout.
    pub(crate) fn hide_what_is_new(&self, no_gc: &NoGC) {
        if self.hiding().borrow().new_css.is_empty() {
            return;
        }
        let document = self.Document();
        // Without an element there is nothing to hide yet.
        let Some(root) = document.GetDocumentElement() else {
            return;
        };
        let css = std::mem::take(&mut self.hiding().borrow_mut().new_css);
        let lock = &document.shared_style_locks().ua_or_user;
        // Sanderling: cache parsed cosmetic hiding stylesheets across main doc and iframes.
        let contents = StylesheetContentsCache::get_or_insert_user(
            &css,
            lock,
            UrlExtraData(document.url().get_arc()),
            QuirksMode::NoQuirks,
        );
        let stylesheet = ServoArc::new(Stylesheet {
            contents: lock.wrap(contents),
            shared_lock: lock.clone(),
            media: ServoArc::new(lock.wrap(MediaList::empty())),
            disabled: AtomicBool::new(false),
        });
        document.add_stylesheet_to_stylist(stylesheet, None);
        root.upcast::<Node>().dirty(no_gc, NodeDamage::Style);
    }

    pub(crate) fn has_ad_blocker_script(&self) -> bool {
        let hiding = self.hiding().borrow();
        !hiding.has_run_script &&
            hiding.rules.as_ref().is_some_and(|rules| rules.script().is_some())
    }

    /// Call this before the page's own scripts run. Does nothing the second time.
    pub(crate) fn run_ad_blocker_script(&self, cx: &mut JSContext) {
        if !self.has_ad_blocker_script() {
            return;
        }
        self.hiding().borrow_mut().has_run_script = true;
        let rules = self.hiding().borrow().rules.clone();
        let Some(script) = rules.as_ref().and_then(|rules| rules.script()) else {
            return;
        };
        let global_scope = self.upcast::<GlobalScope>();
        let mut realm = enter_auto_realm(cx, global_scope);
        _ = global_scope.evaluate_js_on_global(
            &mut realm.current_realm(),
            script.into(),
            "",
            None,
            None,
        );
    }

    /// Whether a script with its text in the page must not run.
    pub(crate) fn is_script_blocked(&self, text: &str) -> bool {
        let hiding = self.hiding().borrow();
        hiding.rules.as_ref().is_some_and(|rules| rules.blocks_script(text))
    }

    /// Whether the ad blocker blocks a frame or an image of this page.
    pub(crate) fn is_blocked(&self, url: &ServoUrl, content: Content) -> bool {
        matches!(url.scheme(), "http" | "https") &&
            page_filter::get().is_some_and(|filter| {
                let page = self.Document().url();
                filter.blocks(self.webview_id(), page.as_url(), url.as_url(), content)
            })
    }

    /// Hides a frame or an image that was blocked, which would leave an empty box.
    pub(crate) fn hide_blocked(&self, no_gc: &NoGC, element: &Element) {
        let source = element.get_string_attribute(&local_name!("src")).to_string();
        let mut selector = format!("{}[src=\"", element.local_name());
        for character in source.chars() {
            match character {
                '"' | '\\' => selector.extend(['\\', character]),
                character if character.is_control() => {
                    let _ = write!(selector, "\\{:x} ", u32::from(character));
                },
                character => selector.push(character),
            }
        }
        selector.push_str("\"]");
        let mut hiding = self.hiding().borrow_mut();
        let PageHiding { new_css, hidden, .. } = &mut *hiding;
        PageHiding::hide(new_css, hidden, &selector);
        drop(hiding);
        // So that there is a layout.
        element.upcast::<Node>().dirty(no_gc, NodeDamage::Style);
    }

    /// Call this for each new element that HTML does not have.
    pub(crate) fn note_unknown_element(&self, name: &LocalName) {
        let mut hiding = self.hiding().borrow_mut();
        for place in hiding.elements.remove(name).unwrap_or_default() {
            hiding.note(Feature::Element(place));
        }
    }

    /// Looks for reasons to hide an element in an attribute that it gets.
    fn note_attribute(&self, element: &Element, attr: AttrRef<'_>) {
        let hiding: &RefCell<PageHiding> = self.hiding();
        let mut hiding = hiding.borrow_mut();
        if hiding.names.is_none() {
            return;
        }
        hiding.test_attribute(element, attr);
        match (attr.local_name(), &*attr.value()) {
            (&local_name!("class"), AttrValue::TokenList(_, classes)) => {
                for class in classes {
                    if !hiding.classes.contains(class) {
                        hiding.classes.insert(class.clone());
                        hiding.note(Feature::Class(class));
                    }
                }
            },
            (&local_name!("id"), AttrValue::Atom(id)) => {
                if hiding.ids.insert(id.clone()) {
                    hiding.note(Feature::Id(id));
                }
            },
            (&local_name!("href"), value) if element.is::<HTMLAnchorElement>() => {
                hiding.note(Feature::Link(value));
            },
            _ => {},
        }
    }
}

impl Element {
    /// Call this for each new value of an attribute.
    pub(crate) fn note_for_hiding(&self, no_gc: &NoGC, attr: AttrRef<'_>) {
        use crate::dom::node::NodeTraits;
        self.owner_window_unrooted(no_gc).note_attribute(self, attr);
    }
}
