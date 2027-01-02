/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: what the browser's developer tools need to know of a page and what no script of a
//! page may. Only the scripts in the world with the name [`INSPECTOR_WORLD`] get it.

use std::ptr::NonNull;

use js::context::JSContext as SafeJSContext;
use js::conversions::ToJSValConvertible;
use js::jsapi::{CallArgs, JSContext as RawJSContext};
use js::jsval::{JSVal, UndefinedValue};
use js::realm::CurrentRealm;
use rustc_hash::FxHashMap;
use script_bindings::codegen::GenericBindings::CSSRuleListBinding::CSSRuleListMethods;
use script_bindings::codegen::GenericBindings::NodeBinding::NodeMethods;
use script_bindings::codegen::GenericBindings::ShadowRootBinding::ShadowRootMethods;
use script_bindings::codegen::GenericBindings::WindowBinding::WindowMethods;
use script_bindings::root::DomRoot;
use style::selector_parser::PseudoElement;
use style::stylesheets::Origin;

use crate::dom::bindings::conversions::root_from_object;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::str::DOMString;
use crate::dom::css::cssgroupingrule::CSSGroupingRule;
use crate::dom::css::cssrulelist::CSSRuleList;
use crate::dom::css::cssstylerule::CSSStyleRule;
use crate::dom::css::cssstylesheet::CSSStyleSheet;
use crate::dom::element::Element;
use crate::dom::event::eventtarget::EventTarget;
use crate::dom::globalscope::GlobalScope;
use crate::dom::node::{Node, NodeTraits};

/// The embedder makes it, and gives no extension this name.
pub(crate) const INSPECTOR_WORLD: &str = "inspector";

/// `__sanderlingInspect(what, object, more)`:
///
/// - `"matched", element, pseudo`: the rules of the page's stylesheets that count for the element,
///   or for its `"before"` or `"after"`, as an array of `CSSStyleRule`. The strongest is first.
///   Undefined if the element has no style, as inside what is not displayed.
/// - `"sheets", node`: all stylesheets of the node's document or shadow tree, as an array. Those
///   that scripts of the page have adopted are among them.
/// - `"rules", sheet`: its `cssRules`, also if it is from another site.
/// - `"shadow", element`: its shadow root, also if that is closed, but not the browser's own.
/// - `"highlight", node`: shows on the page where the node is. Without one, shows nothing.
/// - `"listeners", target`: what it listens for, as an array of texts: `c` for those that are
///   called while the event is on its way down or else `b`, and the type.
/// - `"parent"`: the id of the frame around this one, as `__sanderlingFrame` gives it.
pub(crate) const INSPECT_FUNCTION: &std::ffi::CStr = c"__sanderlingInspect";

/// See [`INSPECT_FUNCTION`].
#[expect(unsafe_code)]
pub(crate) unsafe extern "C" fn inspect(
    cx: *mut RawJSContext,
    argc: libc::c_uint,
    vp: *mut JSVal,
) -> bool {
    // SAFETY: The engine calls this native function with a valid context.
    let mut cx = unsafe { SafeJSContext::from_ptr(NonNull::new(cx).unwrap()) };
    let args = unsafe { CallArgs::from_vp(vp, argc) };
    let mut realm = CurrentRealm::assert(&mut cx);
    let what = super::userscripts::text_argument(&mut realm, &args, 0);
    let argument = args.get(1).get();
    let object = argument.is_object().then(|| argument.to_object());
    rooted!(&in(&mut realm) let mut value = UndefinedValue());
    macro_rules! object {
        ($class:ty) => {
            object.and_then(|object| {
                unsafe { root_from_object::<$class>(&mut realm, object) }.ok()
            })
        };
    }
    match what.as_str() {
        "matched" => {
            let pseudo = super::userscripts::text_argument(&mut realm, &args, 2);
            if let Some(element) = object!(Element)
                && let Some(rules) = matched_rules(&mut realm, &element, &pseudo)
            {
                rules.to_jsval(&mut realm, value.handle_mut());
            }
        },
        "sheets" => {
            if let Some(node) = object!(Node) {
                stylesheets(&mut realm, &node).to_jsval(&mut realm, value.handle_mut());
            }
        },
        "rules" => {
            if let Some(sheet) = object!(CSSStyleSheet) {
                sheet.rulelist(&mut realm).to_jsval(&mut realm, value.handle_mut());
            }
        },
        "shadow" => {
            if let Some(root) = object!(Element)
                .and_then(|element| element.shadow_root())
                .filter(|root| !root.is_user_agent_widget())
            {
                root.to_jsval(&mut realm, value.handle_mut());
            }
        },
        "highlight" => {
            let node = object!(Node);
            let global = GlobalScope::from_current_realm(&mut realm);
            let document = global.as_window().Document();
            // It may have gone into another document.
            let node = node.filter(|node| node.owner_document() == document);
            if document.highlighted_dom_node() != node {
                document.highlight_dom_node(node.as_deref());
            }
        },
        "listeners" => {
            if let Some(target) = object!(EventTarget) {
                let names: Vec<_> = target
                    .listeners_for_inspector()
                    .into_iter()
                    .map(DOMString::from)
                    .collect();
                names.to_jsval(&mut realm, value.handle_mut());
            }
        },
        "parent" => {
            let global = GlobalScope::from_current_realm(&mut realm);
            let window = global.as_window().window_proxy();
            if let Some(parent) = window.parent() {
                DOMString::from(format!("{:?}", parent.browsing_context_id()))
                    .to_jsval(&mut realm, value.handle_mut());
            }
        },
        _ => {},
    }
    args.rval().set(value.get());
    true
}

fn stylesheets(cx: &mut SafeJSContext, node: &Node) -> Vec<DomRoot<CSSStyleSheet>> {
    let owner = node.stylesheet_list_owner();
    (0..owner.stylesheet_count())
        .filter_map(|index| owner.stylesheet_at(cx, index))
        .filter(|sheet| sheet.origin() == Origin::Author)
        .collect()
}

/// The style engine knows which declarations count and in what order, layers, scopes and the like
/// included. What is left is to find the rules that they belong to.
fn matched_rules(
    cx: &mut SafeJSContext,
    element: &Element,
    pseudo: &str,
) -> Option<Vec<DomRoot<CSSStyleRule>>> {
    let style = element.style(cx)?;
    let style = match pseudo {
        "" => Some(style),
        "before" => element.pseudo_style_without_reflow(&PseudoElement::Before),
        "after" => element.pseudo_style_without_reflow(&PseudoElement::After),
        _ => None,
    }?;
    let blocks: Vec<usize> = style
        .rules
        .as_ref()?
        .self_and_ancestors()
        .filter_map(|node| Some(node.style_source()?.get().raw_ptr().as_ptr() as usize))
        .collect();
    let mut wanted: FxHashMap<usize, Option<DomRoot<CSSStyleRule>>> =
        blocks.iter().map(|block| (*block, None)).collect();

    let node = element.upcast::<Node>();
    let mut sheets = stylesheets(cx, node);
    // `:host` and `::slotted` come from the trees inside and around.
    if let Some(root) = element.shadow_root().filter(|root| !root.is_user_agent_widget()) {
        sheets.extend(stylesheets(cx, root.upcast()));
    }
    if let Some(root) = node.containing_shadow_root() {
        sheets.extend(stylesheets(cx, root.Host().upcast()));
    }
    if let Some(root) = node
        .GetParentElement()
        .and_then(|parent| parent.shadow_root())
        .filter(|root| !root.is_user_agent_widget())
    {
        sheets.extend(stylesheets(cx, root.upcast()));
    }
    for sheet in sheets {
        let rules = sheet.rulelist(cx);
        find_rules(cx, &rules, &mut wanted);
    }
    let mut found = Vec::new();
    for block in blocks {
        // The same block is there twice if some of it is `!important`.
        if let Some(rule) = wanted.get_mut(&block).and_then(Option::take) {
            found.push(rule);
        }
    }
    Some(found)
}

fn find_rules(
    cx: &mut SafeJSContext,
    list: &CSSRuleList,
    wanted: &mut FxHashMap<usize, Option<DomRoot<CSSStyleRule>>>,
) {
    for index in 0..list.Length() {
        let Some(rule) = list.Item(cx, index) else {
            continue;
        };
        if let Some(rule) = rule.downcast::<CSSStyleRule>() &&
            let Some(place) = wanted.get_mut(&rule.block_id())
        {
            *place = Some(DomRoot::from_ref(rule));
        }
        // A style rule can have rules inside too.
        if let Some(group) = rule.downcast::<CSSGroupingRule>() {
            let inner = group.rulelist_for_inspector(cx);
            find_rules(cx, &inner, wanted);
        }
    }
}
