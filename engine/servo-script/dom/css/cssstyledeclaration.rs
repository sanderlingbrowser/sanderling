/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::RefCell;
use std::cmp::Ordering;
use std::sync::LazyLock;
use std::sync::atomic::Ordering as AtomicOrdering;

use dom_struct::dom_struct;
use js::context::{JSContext, NoGC};
use script_bindings::reflector::{Reflector, reflect_dom_object};
use servo_arc::Arc;
use servo_url::ServoUrl;
use smallvec::SmallVec;
use style::context::QuirksMode;
use style::error_reporting::ParseErrorReporter;
use style::properties::{
    Importance, LonghandId, PropertyDeclaration, PropertyDeclarationBlock, PropertyDeclarationId,
    PropertyId, ShorthandId, SourcePropertyDeclaration, parse_one_declaration_into,
    parse_style_attribute,
};
use style::selector_parser::PseudoElement;
use style::shared_lock::Locked;
use style::stylesheets::{CssRuleType, Origin, StylesheetInDocument, UrlExtraData};
use style_traits::ParsingMode;

use super::cssrule::CSSRule;
use super::fast_parse::{self, FastParseResult};
use super::stylesheetcontentscache::active_css_error_reporter;
use crate::dom::bindings::codegen::Bindings::CSSStyleDeclarationBinding::CSSStyleDeclarationMethods;
use crate::dom::bindings::codegen::Bindings::WindowBinding::WindowMethods;
use crate::dom::bindings::error::{Error, ErrorResult, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::element::Element;
use crate::dom::htmloptgroupelement::HTMLOptGroupElement;
use crate::dom::htmloptionelement::HTMLOptionElement;
use crate::dom::node::{Node, NodeTraits};
use crate::dom::types::CSSFontFaceDescriptors;
use crate::dom::window::Window;

/// Sanderling: returns whether a `PropertyDeclarationBlock` must be copy-on-write cloned
/// before any CSSOM mutation (either because it entered Stylo's RuleTree or was marked
/// immutable by a persistent cross-reflow style cache such as MPC / RuleCache).
#[inline]
fn block_is_immutable(block: &PropertyDeclarationBlock) -> bool {
    block.is_cached_immutable() || block.immutable.load(AtomicOrdering::Relaxed)
}

/// Sanderling: fast property-value read from a `PropertyDeclarationBlock` that avoids
/// heap-allocating a `String` on absent longhands/shorthands and common keyword values.
fn get_property_value_from_block(pdb: &PropertyDeclarationBlock, id: &PropertyId) -> DOMString {
    if pdb.is_empty() {
        return DOMString::new();
    }
    match id.as_shorthand() {
        Err(longhand_or_custom) => {
            let Some((decl, _)) = pdb.get(longhand_or_custom) else {
                return DOMString::new();
            };
            if let Some(static_str) = fast_parse::try_serialize_static_declaration(decl) {
                return DOMString::from_static(static_str);
            }
            let mut string = String::new();
            decl.to_css(&mut string).unwrap();
            DOMString::from(string)
        },
        Ok(shorthand) => {
            if !shorthand
                .longhands()
                .all(|l| pdb.contains(PropertyDeclarationId::Longhand(l)))
            {
                return DOMString::new();
            }
            let mut string = String::new();
            pdb.shorthand_to_css(shorthand, &mut string).unwrap();
            DOMString::from(string)
        },
    }
}

// http://dev.w3.org/csswg/cssom/#the-cssstyledeclaration-interface
#[dom_struct]
pub(crate) struct CSSStyleDeclaration {
    reflector_: Reflector,
    owner: CSSStyleOwner,
    /// Whether or not this is a read only style declaration. Read only declarations
    /// are used for `getComputedStyle`, while writable ones are used for the `style`
    /// accessors.
    readonly: bool,
    #[no_trace]
    pseudo: Option<PseudoElement>,
}

#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) enum CSSStyleOwner {
    /// Used when calling `getComputedStyle()` with an invalid pseudo-element selector.
    /// See <https://drafts.csswg.org/cssom/#dom-window-getcomputedstyle>
    Null,
    Element(Dom<Element>),
    CSSRule(
        Dom<CSSRule>,
        #[ignore_malloc_size_of = "Stylo"]
        #[no_trace]
        RefCell<Arc<Locked<PropertyDeclarationBlock>>>,
    ),
}

impl CSSStyleOwner {
    /// Sanderling: apply a single fast-parsed declaration with CoW immutability tracking
    /// and a read-lock no-op short-circuit before cloning immutable/cached blocks.
    fn apply_fast_declaration(
        &self,
        cx: &mut JSContext,
        decl: PropertyDeclaration,
        importance: Importance,
    ) {
        match *self {
            CSSStyleOwner::Null => unreachable!(
                "CSSStyleDeclaration should always be read-only when CSSStyleOwner is Null"
            ),
            CSSStyleOwner::Element(ref element) => {
                enum Outcome {
                    NoOp,
                    InPlaceChanged,
                    NewBlock(Arc<Locked<PropertyDeclarationBlock>>),
                }

                let outcome = {
                    let no_gc = cx.no_gc();
                    let document = element.owner_document_unrooted(no_gc);
                    let shared_lock = document.style_shared_author_lock();
                    let style_attr = element.style_attribute().borrow();

                    if let Some(ref existing_pdb) = *style_attr {
                        let needs_cow = element
                            .needs_preserved_style_attribute_after_change_unrooted(no_gc) || {
                            let guard = shared_lock.read();
                            block_is_immutable(existing_pdb.read_with(&guard))
                        };
                        if needs_cow {
                            let guard = shared_lock.read();
                            let read_block = existing_pdb.read_with(&guard);
                            if !read_block.would_longhand_update_change(&decl, importance) {
                                Outcome::NoOp
                            } else {
                                let mut cloned = read_block.clone();
                                drop(guard);
                                cloned.set_longhand_fast(decl, importance);
                                Outcome::NewBlock(Arc::new(shared_lock.wrap(cloned)))
                            }
                        } else {
                            let mut guard = shared_lock.write();
                            if existing_pdb
                                .write_with(&mut guard)
                                .set_longhand_fast(decl, importance)
                            {
                                Outcome::InPlaceChanged
                            } else {
                                Outcome::NoOp
                            }
                        }
                    } else {
                        let new_pdb = PropertyDeclarationBlock::with_one(decl, importance);
                        Outcome::NewBlock(Arc::new(shared_lock.wrap(new_pdb)))
                    }
                };

                match outcome {
                    Outcome::NoOp => {},
                    Outcome::InPlaceChanged => element.commit_in_place_style_mutation(cx),
                    Outcome::NewBlock(new_pdb) => {
                        element.commit_new_style_declaration_block(cx, new_pdb);
                    },
                }
            },
            CSSStyleOwner::CSSRule(ref rule, ref pdb) => {
                rule.parent_stylesheet().will_modify(cx.no_gc());
                let changed = {
                    let mut guard = rule.shared_lock().write();
                    pdb.borrow()
                        .write_with(&mut guard)
                        .set_longhand_fast(decl, importance)
                };
                if changed {
                    rule.parent_stylesheet().notify_invalidations(cx.no_gc());
                }
            },
        }
    }

    /// Sanderling: apply multiple fast-parsed declarations (from a 1-value shorthand) with
    /// CoW immutability tracking and read-lock no-op checking.
    fn apply_fast_declarations(
        &self,
        cx: &mut JSContext,
        decls: SmallVec<[PropertyDeclaration; 4]>,
        importance: Importance,
    ) {
        match *self {
            CSSStyleOwner::Null => unreachable!(
                "CSSStyleDeclaration should always be read-only when CSSStyleOwner is Null"
            ),
            CSSStyleOwner::Element(ref element) => {
                enum Outcome {
                    NoOp,
                    InPlaceChanged,
                    NewBlock(Arc<Locked<PropertyDeclarationBlock>>),
                }

                let outcome = {
                    let no_gc = cx.no_gc();
                    let document = element.owner_document_unrooted(no_gc);
                    let shared_lock = document.style_shared_author_lock();
                    let style_attr = element.style_attribute().borrow();

                    if let Some(ref existing_pdb) = *style_attr {
                        let needs_cow = element
                            .needs_preserved_style_attribute_after_change_unrooted(no_gc) || {
                            let guard = shared_lock.read();
                            block_is_immutable(existing_pdb.read_with(&guard))
                        };
                        if needs_cow {
                            let guard = shared_lock.read();
                            let read_block = existing_pdb.read_with(&guard);
                            if !decls
                                .iter()
                                .any(|d| read_block.would_longhand_update_change(d, importance))
                            {
                                Outcome::NoOp
                            } else {
                                let mut cloned = read_block.clone();
                                drop(guard);
                                for decl in decls {
                                    cloned.set_longhand_fast(decl, importance);
                                }
                                Outcome::NewBlock(Arc::new(shared_lock.wrap(cloned)))
                            }
                        } else {
                            let mut guard = shared_lock.write();
                            let writable = existing_pdb.write_with(&mut guard);
                            let mut changed = false;
                            for decl in decls {
                                changed |= writable.set_longhand_fast(decl, importance);
                            }
                            if changed {
                                Outcome::InPlaceChanged
                            } else {
                                Outcome::NoOp
                            }
                        }
                    } else {
                        let mut new_pdb = PropertyDeclarationBlock::new();
                        for decl in decls {
                            new_pdb.set_longhand_fast(decl, importance);
                        }
                        Outcome::NewBlock(Arc::new(shared_lock.wrap(new_pdb)))
                    }
                };

                match outcome {
                    Outcome::NoOp => {},
                    Outcome::InPlaceChanged => element.commit_in_place_style_mutation(cx),
                    Outcome::NewBlock(new_pdb) => {
                        element.commit_new_style_declaration_block(cx, new_pdb);
                    },
                }
            },
            CSSStyleOwner::CSSRule(ref rule, ref pdb) => {
                rule.parent_stylesheet().will_modify(cx.no_gc());
                let changed = {
                    let mut guard = rule.shared_lock().write();
                    let borrowed = pdb.borrow();
                    let writable = borrowed.write_with(&mut guard);
                    let mut changed = false;
                    for decl in decls {
                        changed |= writable.set_longhand_fast(decl, importance);
                    }
                    changed
                };
                if changed {
                    rule.parent_stylesheet().notify_invalidations(cx.no_gc());
                }
            },
        }
    }

    /// Sanderling: commit a `SourcePropertyDeclaration` produced by Stylo's full `cssparser`
    /// fallback, enforcing CoW cloning whenever the existing block is immutable/cached or
    /// preserved for mutation observers / custom elements.
    fn apply_source_declarations(
        &self,
        cx: &mut JSContext,
        mut declarations: SourcePropertyDeclaration,
        importance: Importance,
    ) {
        match *self {
            CSSStyleOwner::Null => unreachable!(
                "CSSStyleDeclaration should always be read-only when CSSStyleOwner is Null"
            ),
            CSSStyleOwner::Element(ref element) => {
                enum Outcome {
                    NoOp,
                    InPlaceChanged,
                    NewBlock(Arc<Locked<PropertyDeclarationBlock>>),
                }

                let outcome = {
                    let no_gc = cx.no_gc();
                    let document = element.owner_document_unrooted(no_gc);
                    let shared_lock = document.style_shared_author_lock();
                    let style_attr = element.style_attribute().borrow();

                    if let Some(ref existing_pdb) = *style_attr {
                        let needs_cow = element
                            .needs_preserved_style_attribute_after_change_unrooted(no_gc) || {
                            let guard = shared_lock.read();
                            block_is_immutable(existing_pdb.read_with(&guard))
                        };
                        if needs_cow {
                            let guard = shared_lock.read();
                            let read_block = existing_pdb.read_with(&guard);
                            let mut updates = Default::default();
                            if !read_block.prepare_for_update(&declarations, importance, &mut updates) {
                                Outcome::NoOp
                            } else {
                                let mut cloned = read_block.clone();
                                drop(guard);
                                cloned.update(declarations.drain(), importance, &mut updates);
                                Outcome::NewBlock(Arc::new(shared_lock.wrap(cloned)))
                            }
                        } else {
                            let mut guard = shared_lock.write();
                            let writable = existing_pdb.write_with(&mut guard);
                            let mut updates = Default::default();
                            if !writable.prepare_for_update(&declarations, importance, &mut updates) {
                                Outcome::NoOp
                            } else {
                                writable.update(declarations.drain(), importance, &mut updates);
                                Outcome::InPlaceChanged
                            }
                        }
                    } else {
                        let mut new_pdb = PropertyDeclarationBlock::new();
                        let mut updates = Default::default();
                        if !new_pdb.prepare_for_update(&declarations, importance, &mut updates) {
                            Outcome::NoOp
                        } else {
                            new_pdb.update(declarations.drain(), importance, &mut updates);
                            if new_pdb.declarations().is_empty() {
                                Outcome::NoOp
                            } else {
                                Outcome::NewBlock(Arc::new(shared_lock.wrap(new_pdb)))
                            }
                        }
                    }
                };

                match outcome {
                    Outcome::NoOp => {},
                    Outcome::InPlaceChanged => element.commit_in_place_style_mutation(cx),
                    Outcome::NewBlock(new_pdb) => {
                        element.commit_new_style_declaration_block(cx, new_pdb);
                    },
                }
            },
            CSSStyleOwner::CSSRule(ref rule, ref pdb) => {
                rule.parent_stylesheet().will_modify(cx.no_gc());
                let changed = {
                    let mut guard = rule.shared_lock().write();
                    let borrowed = pdb.borrow();
                    let writable = borrowed.write_with(&mut guard);
                    let mut updates = Default::default();
                    if writable.prepare_for_update(&declarations, importance, &mut updates) {
                        writable.update(declarations.drain(), importance, &mut updates);
                        true
                    } else {
                        false
                    }
                };
                if changed {
                    rule.parent_stylesheet().notify_invalidations(cx.no_gc());
                }
            },
        }
    }

    /// Sanderling: remove a property with O(1) absence short-circuit and CoW immutability guard.
    fn remove_property_fast(
        &self,
        cx: &mut JSContext,
        id: &PropertyId,
        return_old_value: bool,
    ) -> DOMString {
        match *self {
            CSSStyleOwner::Null => unreachable!(
                "CSSStyleDeclaration should always be read-only when CSSStyleOwner is Null"
            ),
            CSSStyleOwner::Element(ref element) => {
                enum RemoveOutcome {
                    InPlaceChanged(DOMString),
                    NewBlock(Arc<Locked<PropertyDeclarationBlock>>, DOMString),
                }

                let outcome = {
                    let no_gc = cx.no_gc();
                    let style_attr = element.style_attribute().borrow();
                    let Some(ref existing_pdb) = *style_attr else {
                        return DOMString::new();
                    };
                    let document = element.owner_document_unrooted(no_gc);
                    let shared_lock = document.style_shared_author_lock();
                    let needs_cow = element
                        .needs_preserved_style_attribute_after_change_unrooted(no_gc) || {
                        let guard = shared_lock.read();
                        block_is_immutable(existing_pdb.read_with(&guard))
                    };
                    if needs_cow {
                        let guard = shared_lock.read();
                        let read_block = existing_pdb.read_with(&guard);
                        let Some(first_idx) = read_block.first_declaration_to_remove(id) else {
                            return DOMString::new();
                        };
                        let old_value = if return_old_value {
                            get_property_value_from_block(read_block, id)
                        } else {
                            DOMString::new()
                        };
                        let mut cloned = read_block.clone();
                        drop(guard);
                        cloned.remove_property(id, first_idx);
                        RemoveOutcome::NewBlock(Arc::new(shared_lock.wrap(cloned)), old_value)
                    } else {
                        let mut guard = shared_lock.write();
                        let writable = existing_pdb.write_with(&mut guard);
                        let Some(first_idx) = writable.first_declaration_to_remove(id) else {
                            return DOMString::new();
                        };
                        let old_value = if return_old_value {
                            get_property_value_from_block(writable, id)
                        } else {
                            DOMString::new()
                        };
                        writable.remove_property(id, first_idx);
                        RemoveOutcome::InPlaceChanged(old_value)
                    }
                };

                match outcome {
                    RemoveOutcome::InPlaceChanged(old_value) => {
                        element.commit_in_place_style_mutation(cx);
                        old_value
                    },
                    RemoveOutcome::NewBlock(new_pdb, old_value) => {
                        element.commit_new_style_declaration_block(cx, new_pdb);
                        old_value
                    },
                }
            },
            CSSStyleOwner::CSSRule(ref rule, ref pdb) => {
                rule.parent_stylesheet().will_modify(cx.no_gc());
                let (changed, old_value) = {
                    let mut guard = rule.shared_lock().write();
                    let borrowed = pdb.borrow();
                    let writable = borrowed.write_with(&mut guard);
                    if let Some(first_idx) = writable.first_declaration_to_remove(id) {
                        let old_value = if return_old_value {
                            get_property_value_from_block(writable, id)
                        } else {
                            DOMString::new()
                        };
                        writable.remove_property(id, first_idx);
                        (true, old_value)
                    } else {
                        (false, DOMString::new())
                    }
                };
                if changed {
                    rule.parent_stylesheet().notify_invalidations(cx.no_gc());
                }
                old_value
            },
        }
    }

    fn quirks_mode(&self, no_gc: &NoGC) -> QuirksMode {
        match *self {
            CSSStyleOwner::Null => {
                unreachable!("Should never try to access quirks_mode of CSSStyleOwner::Null")
            },
            CSSStyleOwner::Element(ref el) => el.owner_document_unrooted(no_gc).quirks_mode(),
            CSSStyleOwner::CSSRule(ref rule, _) => {
                rule.global().as_window().Document().quirks_mode()
            },
        }
    }

    fn window(&self) -> DomRoot<Window> {
        match *self {
            CSSStyleOwner::Null => {
                unreachable!("Should never try to access window of CSStyleOwner::Null")
            },
            CSSStyleOwner::Element(ref el) => el.owner_window(),
            CSSStyleOwner::CSSRule(ref rule, _) => DomRoot::from_ref(rule.global().as_window()),
        }
    }

    fn base_url(&self) -> ServoUrl {
        match *self {
            CSSStyleOwner::Null => {
                unreachable!("Should never try to access base URL of CSStyleOwner::Null")
            },
            CSSStyleOwner::Element(ref el) => el.owner_document().base_url(),
            CSSStyleOwner::CSSRule(ref rule, _) => ServoUrl::from({
                let guard = rule.shared_lock().read();
                rule.parent_stylesheet()
                    .style_stylesheet()
                    .contents(&guard)
                    .url_data
                    .0
                    .clone()
            }),
        }
    }
}

#[derive(MallocSizeOf, PartialEq)]
pub(crate) enum CSSModificationAccess {
    ReadWrite,
    Readonly,
}

macro_rules! css_properties(
    ( $([$getter:ident, $setter:ident, $id:expr],)* ) => (
        $(
            fn $getter(&self, no_gc: &NoGC) -> DOMString {
                debug_assert!(
                    $id.enabled_for_all_content(),
                    "Someone forgot a #[Pref] annotation"
                );
                self.get_property_value(no_gc, $id)
            }
            fn $setter(&self, cx: &mut JSContext, value: DOMString) -> ErrorResult {
                debug_assert!(
                    $id.enabled_for_all_content(),
                    "Someone forgot a #[Pref] annotation"
                );
                // Sanderling: pass `""` directly without constructing a temporary `DOMString`.
                self.set_property_inner(cx, PotentiallyParsedPropertyId::Parsed($id), value, "")
            }
        )*
    );
);

impl CSSStyleDeclaration {
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    pub(crate) fn new_inherited(
        owner: CSSStyleOwner,
        pseudo: Option<PseudoElement>,
        modification_access: CSSModificationAccess,
    ) -> CSSStyleDeclaration {
        // If creating a CSSStyleDeclaration with CSSSStyleOwner::Null, this should always
        // be in read-only mode.
        assert!(
            !matches!(owner, CSSStyleOwner::Null) ||
                modification_access == CSSModificationAccess::Readonly
        );

        CSSStyleDeclaration {
            reflector_: Reflector::new(),
            owner,
            readonly: modification_access == CSSModificationAccess::Readonly,
            pseudo,
        }
    }

    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    pub(crate) fn new(
        cx: &mut JSContext,
        global: &Window,
        owner: CSSStyleOwner,
        pseudo: Option<PseudoElement>,
        modification_access: CSSModificationAccess,
    ) -> DomRoot<CSSStyleDeclaration> {
        reflect_dom_object(
            cx,
            Box::new(CSSStyleDeclaration::new_inherited(
                owner,
                pseudo,
                modification_access,
            )),
            global,
        )
    }

    fn is_empty(&self, no_gc: &NoGC) -> bool {
        match &self.owner {
            CSSStyleOwner::Null => true,
            CSSStyleOwner::Element(element) => {
                if !self.readonly {
                    return false;
                }
                let node = element.upcast::<Node>();
                if node.is_in_flat_tree(no_gc) {
                    return false;
                }
                // This is a workaround for https://github.com/servo/servo/issues/50248.
                // `<option>` and `<optgroup>` are always considered part of the tree
                // for `getComputedStyle` when they are connected.
                !node.is_connected() ||
                    (!node.is::<HTMLOptionElement>() && !node.is::<HTMLOptGroupElement>())
            },
            CSSStyleOwner::CSSRule(..) => false,
        }
    }

    pub(crate) fn update_property_declaration_block(
        &self,
        pdb: &Arc<Locked<PropertyDeclarationBlock>>,
    ) {
        if let CSSStyleOwner::CSSRule(_, pdb_cell) = &self.owner {
            *pdb_cell.borrow_mut() = pdb.clone();
        } else {
            panic!("update_rule called on CSSStyleDeclaration with a Element owner");
        }
    }

    fn get_computed_style(&self, no_gc: &NoGC, property: PropertyId) -> DOMString {
        match self.owner {
            CSSStyleOwner::CSSRule(..) => {
                panic!("get_computed_style called on CSSStyleDeclaration with a CSSRule owner")
            },
            CSSStyleOwner::Element(ref element) => {
                if self.is_empty(no_gc) {
                    return DOMString::new();
                }
                // Sanderling: pass the owning `Element` directly so `Window` can bypass
                // full-document `layout_reflow` when the element and its ancestors are clean
                // (Worker 8D contract).
                DOMString::from(
                    element
                        .owner_window_unrooted(no_gc)
                        .resolved_style_query_for_element(element, self.pseudo, property),
                )
            },
            CSSStyleOwner::Null => DOMString::new(),
        }
    }

    fn get_property_value(&self, no_gc: &NoGC, id: PropertyId) -> DOMString {
        if matches!(self.owner, CSSStyleOwner::Null) {
            return DOMString::new();
        }

        if self.readonly {
            // Readonly style declarations are used for getComputedStyle.
            return self.get_computed_style(no_gc, id);
        }

        match self.owner {
            CSSStyleOwner::Null => unreachable!(),
            CSSStyleOwner::Element(ref el) => {
                let style_attr = el.style_attribute().borrow();
                let Some(ref pdb) = *style_attr else {
                    return DOMString::new();
                };
                let document = el.owner_document_unrooted(no_gc);
                let guard = document.style_shared_author_lock().read();
                get_property_value_from_block(pdb.read_with(&guard), &id)
            },
            CSSStyleOwner::CSSRule(ref rule, ref pdb) => {
                let guard = rule.shared_lock().read();
                get_property_value_from_block(pdb.borrow().read_with(&guard), &id)
            },
        }
    }

    /// <https://drafts.csswg.org/cssom/#dom-cssstyledeclaration-setproperty>
    ///
    /// This function receives a `PotentiallyParsedPropertyId` instead of a `DOMString` in case
    /// the caller already has a parsed property ID.
    fn set_property_inner(
        &self,
        cx: &mut JSContext,
        id: PotentiallyParsedPropertyId,
        value: DOMString,
        priority: &str,
    ) -> ErrorResult {
        // Step 1. If the readonly flag is set, then throw a NoModificationAllowedError exception.
        if self.readonly {
            return Err(Error::NoModificationAllowed(Some(
                "This CSS style declaration is read-only".into(),
            )));
        }

        let id = match id {
            PotentiallyParsedPropertyId::Parsed(id) => {
                if !id.enabled_for_all_content() {
                    return Ok(());
                }

                id
            },
            PotentiallyParsedPropertyId::NotParsed(unparsed) => {
                match PropertyId::parse_enabled_for_all_content(&unparsed.str()) {
                    Ok(id) => id,
                    Err(..) => return Ok(()),
                }
            },
        };

        // Step 3. If value is the empty string, invoke removeProperty()
        // with property as argument and return.
        if value.is_empty() {
            self.owner.remove_property_fast(cx, &id, false);
            return Ok(());
        }

        // Step 4. If priority is not the empty string and is not an ASCII case-insensitive
        // match for the string "important", then return.
        let importance = match priority {
            "" => Importance::Normal,
            p if p.eq_ignore_ascii_case("important") => Importance::Important,
            _ => return Ok(()),
        };

        // Step 5a. Sanderling: Blink/WebKit-style zero-cssparser fast path for hot properties.
        // Avoids `base_url()`, `DomRoot<Document>`, `DomRoot<Window>`, and `cssparser::Parser`.
        let quirks_mode = self.owner.quirks_mode(cx.no_gc());
        match fast_parse::try_parse_fast_property(&id, &value.str(), quirks_mode) {
            FastParseResult::Matched(decl) => {
                self.owner.apply_fast_declaration(cx, decl, importance);
                return Ok(());
            },
            FastParseResult::MatchedMultiple(decls) => {
                self.owner.apply_fast_declarations(cx, decls, importance);
                return Ok(());
            },
            FastParseResult::Fallback => {},
        }

        // Step 5b. Full Stylo parser fallback (lazily computes `base_url` only here).
        let base_url = UrlExtraData(self.owner.base_url().get_arc());
        let window = self.owner.window();
        let mut declarations = SourcePropertyDeclaration::default();
        let result = parse_one_declaration_into(
            &mut declarations,
            id,
            &value.str(),
            Origin::Author,
            &base_url,
            // Sanderling: gate CSS error reporting when DevTools/info logs are off.
            active_css_error_reporter(&window).map(|reporter| reporter as &dyn ParseErrorReporter),
            ParsingMode::DEFAULT,
            quirks_mode,
            CssRuleType::Style,
        );

        // Step 6
        if result.is_err() {
            return Ok(());
        }

        // Step 7 & Step 8
        self.owner
            .apply_source_declarations(cx, declarations, importance);

        Ok(())
    }
}

pub(crate) static ENABLED_LONGHAND_PROPERTIES: LazyLock<Vec<LonghandId>> = LazyLock::new(|| {
    // The 'all' shorthand contains all the enabled longhands with 2 exceptions:
    // 'direction' and 'unicode-bidi', so these must be added afterward.
    let mut enabled_longhands: Vec<LonghandId> = ShorthandId::All.longhands().collect();
    if PropertyId::NonCustom(LonghandId::Direction.into()).enabled_for_all_content() {
        enabled_longhands.push(LonghandId::Direction);
    }
    if PropertyId::NonCustom(LonghandId::UnicodeBidi.into()).enabled_for_all_content() {
        enabled_longhands.push(LonghandId::UnicodeBidi);
    }

    // Sort lexicographically, but with vendor-prefixed properties after standard ones.
    enabled_longhands.sort_unstable_by(|a, b| {
        let a = a.name();
        let b = b.name();
        let is_a_vendor_prefixed = a.starts_with('-');
        let is_b_vendor_prefixed = b.starts_with('-');
        if is_a_vendor_prefixed == is_b_vendor_prefixed {
            a.partial_cmp(b).unwrap()
        } else if is_b_vendor_prefixed {
            Ordering::Less
        } else {
            Ordering::Greater
        }
    });
    enabled_longhands
});

enum PotentiallyParsedPropertyId {
    Parsed(PropertyId),
    NotParsed(DOMString),
}

impl CSSStyleDeclarationMethods<crate::DomTypeHolder> for CSSStyleDeclaration {
    /// <https://dev.w3.org/csswg/cssom/#dom-cssstyledeclaration-length>
    fn Length(&self, no_gc: &NoGC) -> u32 {
        if self.is_empty(no_gc) {
            return 0;
        }

        if self.readonly {
            // Readonly style declarations are used for getComputedStyle.
            // TODO: include custom properties whose computed value is not the guaranteed-invalid value.
            return ENABLED_LONGHAND_PROPERTIES.len() as u32;
        }
        match self.owner {
            CSSStyleOwner::Null => 0,
            CSSStyleOwner::Element(ref el) => {
                let style_attr = el.style_attribute().borrow();
                let Some(ref pdb) = *style_attr else {
                    return 0;
                };
                let document = el.owner_document_unrooted(no_gc);
                let guard = document.style_shared_author_lock().read();
                pdb.read_with(&guard).declarations().len() as u32
            },
            CSSStyleOwner::CSSRule(ref rule, ref pdb) => {
                let guard = rule.shared_lock().read();
                pdb.borrow().read_with(&guard).declarations().len() as u32
            },
        }
    }

    /// <https://dev.w3.org/csswg/cssom/#dom-cssstyledeclaration-item>
    fn Item(&self, no_gc: &NoGC, index: u32) -> DOMString {
        self.IndexedGetter(no_gc, index).unwrap_or_default()
    }

    /// <https://dev.w3.org/csswg/cssom/#dom-cssstyledeclaration-getpropertyvalue>
    fn GetPropertyValue(&self, no_gc: &NoGC, property: DOMString) -> DOMString {
        if let Some(css_font_face_descriptors) = self.downcast::<CSSFontFaceDescriptors>() {
            css_font_face_descriptors.get_property_value(&property.str())
        } else {
            // Sanderling: O(1) short-circuit before parsing `property` when an inline element
            // style declaration has no `style` attribute at all.
            if !self.readonly &&
                matches!(self.owner, CSSStyleOwner::Element(ref el) if el.style_attribute().borrow().is_none())
            {
                return DOMString::new();
            }
            let Ok(id) = PropertyId::parse_enabled_for_all_content(&property.str()) else {
                return DOMString::new();
            };
            self.get_property_value(no_gc, id)
        }
    }

    /// <https://dev.w3.org/csswg/cssom/#dom-cssstyledeclaration-getpropertypriority>
    fn GetPropertyPriority(&self, property: DOMString) -> DOMString {
        if self.is::<CSSFontFaceDescriptors>() {
            // Font face descriptors do not have priorities.
            // https://searchfox.org/firefox-main/rev/91c8ca3faa6ccbb72d65d89401fd31fd3313afc4/layout/style/CSSFontFaceRule.cpp#84-89
            return DOMString::new();
        }

        if self.readonly || matches!(self.owner, CSSStyleOwner::Null) {
            // Readonly style declarations are used for getComputedStyle.
            return DOMString::new();
        }

        if matches!(self.owner, CSSStyleOwner::Element(ref el) if el.style_attribute().borrow().is_none())
        {
            return DOMString::new();
        }

        let id = match PropertyId::parse_enabled_for_all_content(&property.str()) {
            Ok(id) => id,
            Err(..) => return DOMString::new(),
        };

        let is_important = match self.owner {
            CSSStyleOwner::Null => false,
            CSSStyleOwner::Element(ref el) => {
                let style_attr = el.style_attribute().borrow();
                match *style_attr {
                    Some(ref pdb) => {
                        let document = el.owner_document();
                        let guard = document.style_shared_author_lock().read();
                        pdb.read_with(&guard).property_priority(&id).important()
                    },
                    None => false,
                }
            },
            CSSStyleOwner::CSSRule(ref rule, ref pdb) => {
                let guard = rule.shared_lock().read();
                pdb.borrow()
                    .read_with(&guard)
                    .property_priority(&id)
                    .important()
            },
        };

        if is_important {
            DOMString::from_static("important")
        } else {
            // Step 4
            DOMString::new()
        }
    }

    /// <https://dev.w3.org/csswg/cssom/#dom-cssstyledeclaration-setproperty>
    fn SetProperty(
        &self,
        cx: &mut JSContext,
        property: DOMString,
        value: DOMString,
        priority: DOMString,
    ) -> ErrorResult {
        self.set_property_inner(
            cx,
            PotentiallyParsedPropertyId::NotParsed(property),
            value,
            &priority.str(),
        )
    }

    /// <https://dev.w3.org/csswg/cssom/#dom-cssstyledeclaration-removeproperty>
    fn RemoveProperty(&self, cx: &mut JSContext, property: DOMString) -> Fallible<DOMString> {
        // Step 1
        if self.readonly {
            return Err(Error::NoModificationAllowed(Some(
                "This CSS style declaration is read-only".into(),
            )));
        }

        // Sanderling: skip parsing `property` if an element has no inline style block.
        if matches!(self.owner, CSSStyleOwner::Element(ref el) if el.style_attribute().borrow().is_none())
        {
            return Ok(DOMString::new());
        }

        let id = match PropertyId::parse_enabled_for_all_content(&property.str()) {
            Ok(id) => id,
            Err(..) => return Ok(DOMString::new()),
        };

        // Step 6
        Ok(self.owner.remove_property_fast(cx, &id, true))
    }

    /// <https://drafts.csswg.org/cssom/#dom-cssstyledeclaration-parentrule>
    fn GetParentRule(&self, _: &NoGC) -> Option<DomRoot<CSSRule>> {
        if let CSSStyleOwner::CSSRule(rule, _) = &self.owner {
            Some(rule.as_rooted())
        } else {
            None
        }
    }

    /// <https://drafts.csswg.org/cssom/#dom-cssstyleproperties-cssfloat>
    fn CssFloat(&self, no_gc: &NoGC) -> DOMString {
        self.get_property_value(no_gc, PropertyId::NonCustom(LonghandId::Float.into()))
    }

    /// <https://drafts.csswg.org/cssom/#dom-cssstyleproperties-cssfloat>
    fn SetCssFloat(&self, cx: &mut JSContext, value: DOMString) -> ErrorResult {
        self.set_property_inner(
            cx,
            PotentiallyParsedPropertyId::Parsed(PropertyId::NonCustom(LonghandId::Float.into())),
            value,
            "",
        )
    }

    /// <https://dev.w3.org/csswg/cssom/#the-cssstyledeclaration-interface>
    fn IndexedGetter(&self, no_gc: &NoGC, index: u32) -> Option<DOMString> {
        if self.is_empty(no_gc) {
            return None;
        }
        if self.readonly {
            // Readonly style declarations are used for getComputedStyle.
            // TODO: include custom properties whose computed value is not the guaranteed-invalid value.
            let longhand = ENABLED_LONGHAND_PROPERTIES.get(index as usize)?;
            return Some(DOMString::from(longhand.name()));
        }
        match self.owner {
            CSSStyleOwner::Null => None,
            CSSStyleOwner::Element(ref el) => {
                let style_attr = el.style_attribute().borrow();
                let pdb = style_attr.as_ref()?;
                let document = el.owner_document_unrooted(no_gc);
                let guard = document.style_shared_author_lock().read();
                let declaration = pdb.read_with(&guard).declarations().get(index as usize)?;
                Some(DOMString::from(declaration.id().name()))
            },
            CSSStyleOwner::CSSRule(ref rule, ref pdb) => {
                let guard = rule.shared_lock().read();
                let borrowed = pdb.borrow();
                let declaration = borrowed
                    .read_with(&guard)
                    .declarations()
                    .get(index as usize)?;
                Some(DOMString::from(declaration.id().name()))
            },
        }
    }

    /// <https://drafts.csswg.org/cssom/#dom-cssstyledeclaration-csstext>
    fn CssText(&self, no_gc: &NoGC) -> DOMString {
        if self.readonly {
            // Readonly style declarations are used for getComputedStyle.
            return DOMString::new();
        }
        match self.owner {
            CSSStyleOwner::Null => DOMString::new(),
            CSSStyleOwner::Element(ref el) => {
                let style_attr = el.style_attribute().borrow();
                let Some(ref pdb) = *style_attr else {
                    return DOMString::new();
                };
                let document = el.owner_document_unrooted(no_gc);
                let guard = document.style_shared_author_lock().read();
                let block = pdb.read_with(&guard);
                if block.is_empty() {
                    return DOMString::new();
                }
                let mut serialization = String::new();
                block.to_css(&mut serialization).unwrap();
                DOMString::from(serialization)
            },
            CSSStyleOwner::CSSRule(ref rule, ref pdb) => {
                let guard = rule.shared_lock().read();
                let borrowed = pdb.borrow();
                let block = borrowed.read_with(&guard);
                if block.is_empty() {
                    return DOMString::new();
                }
                let mut serialization = String::new();
                block.to_css(&mut serialization).unwrap();
                DOMString::from(serialization)
            },
        }
    }

    /// <https://drafts.csswg.org/cssom/#dom-cssstyledeclaration-csstext>
    fn SetCssText(&self, cx: &mut JSContext, value: DOMString) -> ErrorResult {
        // Step 1. If the readonly flag is set, then throw a NoModificationAllowedError exception.
        if self.readonly {
            return Err(Error::NoModificationAllowed(Some(
                "This CSS style declaration is read-only".into(),
            )));
        }

        match self.owner {
            CSSStyleOwner::Null => unreachable!(
                "CSSStyleDeclaration should always be read-only when CSSStyleOwner is Null"
            ),
            CSSStyleOwner::Element(ref element) => {
                // Sanderling: fast path for clearing `el.style.cssText = ""`.
                if value.is_empty() {
                    enum EmptyOutcome {
                        NoOp,
                        ClearedInPlace,
                        NewEmptyBlock(Arc<Locked<PropertyDeclarationBlock>>),
                    }
                    let outcome = {
                        let no_gc = cx.no_gc();
                        let style_attr = element.style_attribute().borrow();
                        let Some(ref existing_pdb) = *style_attr else {
                            return Ok(());
                        };
                        let document = element.owner_document_unrooted(no_gc);
                        let shared_lock = document.style_shared_author_lock();
                        let (is_empty, is_immutable) = {
                            let guard = shared_lock.read();
                            let block = existing_pdb.read_with(&guard);
                            (block.is_empty(), block_is_immutable(block))
                        };
                        if is_empty &&
                            element.can_fast_commit_style_attribute(no_gc) &&
                            element.has_unserialized_declaration_style_attr(true)
                        {
                            EmptyOutcome::NoOp
                        } else if is_immutable ||
                            element.needs_preserved_style_attribute_after_change_unrooted(no_gc)
                        {
                            EmptyOutcome::NewEmptyBlock(Arc::new(
                                shared_lock.wrap(PropertyDeclarationBlock::new()),
                            ))
                        } else {
                            let mut guard = shared_lock.write();
                            existing_pdb.write_with(&mut guard).clear();
                            EmptyOutcome::ClearedInPlace
                        }
                    };
                    match outcome {
                        EmptyOutcome::NoOp => {},
                        EmptyOutcome::ClearedInPlace => {
                            element.commit_in_place_style_mutation(cx);
                        },
                        EmptyOutcome::NewEmptyBlock(new_pdb) => {
                            element.commit_new_style_declaration_block(cx, new_pdb);
                        },
                    }
                    return Ok(());
                }

                // Step 3: parse into a new declaration block without cloning the old block.
                let new_pdb = {
                    let no_gc = cx.no_gc();
                    let window = element.owner_window_unrooted(no_gc);
                    let document = element.owner_document_unrooted(no_gc);
                    let quirks_mode = document.quirks_mode();
                    let base_url = UrlExtraData(document.base_url().get_arc());
                    parse_style_attribute(
                        &value.str(),
                        &base_url,
                        // Sanderling: gate CSS error reporting when DevTools/info logs are off.
                        active_css_error_reporter(&window)
                            .map(|reporter| reporter as &dyn ParseErrorReporter),
                        quirks_mode,
                        CssRuleType::Style,
                    )
                };

                enum ReplaceOutcome {
                    NoOp,
                    ReplacedInPlace,
                    NewBlock(Arc<Locked<PropertyDeclarationBlock>>),
                }
                let outcome = {
                    let no_gc = cx.no_gc();
                    let document = element.owner_document_unrooted(no_gc);
                    let shared_lock = document.style_shared_author_lock();
                    let style_attr = element.style_attribute().borrow();

                    if let Some(ref existing_pdb) = *style_attr {
                        let (is_equal, is_immutable) = {
                            let guard = shared_lock.read();
                            let block = existing_pdb.read_with(&guard);
                            (*block == new_pdb, block_is_immutable(block))
                        };
                        if is_equal &&
                            element.can_fast_commit_style_attribute(no_gc) &&
                            element.has_unserialized_declaration_style_attr(new_pdb.is_empty())
                        {
                            ReplaceOutcome::NoOp
                        } else if is_immutable ||
                            element.needs_preserved_style_attribute_after_change_unrooted(no_gc)
                        {
                            ReplaceOutcome::NewBlock(Arc::new(shared_lock.wrap(new_pdb)))
                        } else {
                            let mut guard = shared_lock.write();
                            *existing_pdb.write_with(&mut guard) = new_pdb;
                            ReplaceOutcome::ReplacedInPlace
                        }
                    } else if new_pdb.declarations().is_empty() {
                        ReplaceOutcome::NoOp
                    } else {
                        ReplaceOutcome::NewBlock(Arc::new(shared_lock.wrap(new_pdb)))
                    }
                };

                match outcome {
                    ReplaceOutcome::NoOp => {},
                    ReplaceOutcome::ReplacedInPlace => {
                        element.commit_in_place_style_mutation(cx);
                    },
                    ReplaceOutcome::NewBlock(new_pdb) => {
                        element.commit_new_style_declaration_block(cx, new_pdb);
                    },
                }
            },
            CSSStyleOwner::CSSRule(ref rule, ref pdb) => {
                let window = self.owner.window();
                let quirks_mode = window.Document().quirks_mode();
                let base_url = UrlExtraData(self.owner.base_url().get_arc());
                let new_pdb = parse_style_attribute(
                    &value.str(),
                    &base_url,
                    // Sanderling: gate CSS error reporting when DevTools/info logs are off.
                    active_css_error_reporter(&window)
                        .map(|reporter| reporter as &dyn ParseErrorReporter),
                    quirks_mode,
                    CssRuleType::Style,
                );
                rule.parent_stylesheet().will_modify(cx.no_gc());
                let changed = {
                    let mut guard = rule.shared_lock().write();
                    let borrowed = pdb.borrow();
                    let writable = borrowed.write_with(&mut guard);
                    if *writable == new_pdb {
                        false
                    } else {
                        *writable = new_pdb;
                        true
                    }
                };
                if changed {
                    rule.parent_stylesheet().notify_invalidations(cx.no_gc());
                }
            },
        }

        Ok(())
    }

    // https://drafts.csswg.org/cssom/#dom-cssstyledeclaration-_camel_cased_attribute
    style::css_properties_accessors!(css_properties);
}
