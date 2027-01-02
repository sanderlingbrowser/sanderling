/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;

use dom_struct::dom_struct;
use js::context::{JSContext, NoGC};
use script_bindings::dom::UnrootedDom;
use script_bindings::domstring::TracedDOMString;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use stylo_atoms::Atom;

use crate::dom::ChildrenMutation;
use crate::dom::bindings::codegen::Bindings::NodeListBinding::NodeListMethods;
use crate::dom::bindings::root::{Dom, DomRoot, MutNullableDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::document::Document;
use crate::dom::html::htmlelement::HTMLElement;
use crate::dom::html::htmlformelement::HTMLFormElement;
use crate::dom::node::Node;
use crate::dom::window::Window;

#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) enum NodeListType {
    Simple(Vec<Dom<Node>>),
    Children(ChildrenList),
    Labels(LabelsList),
    Radio(RadioList),
    ElementsByName(ElementsByNameList),
}

// https://dom.spec.whatwg.org/#interface-nodelist
#[dom_struct]
pub(crate) struct NodeList {
    reflector_: Reflector,
    list_type: NodeListType,
}

impl NodeList {
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    pub(crate) fn new_inherited(list_type: NodeListType) -> NodeList {
        NodeList {
            reflector_: Reflector::new(),
            list_type,
        }
    }

    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        list_type: NodeListType,
    ) -> DomRoot<NodeList> {
        reflect_dom_object(cx, Box::new(NodeList::new_inherited(list_type)), window)
    }

    pub(crate) fn new_simple_list<T>(
        cx: &mut JSContext,
        window: &Window,
        iter: T,
    ) -> DomRoot<NodeList>
    where
        T: Iterator<Item = DomRoot<Node>>,
    {
        NodeList::new(
            cx,
            window,
            NodeListType::Simple(iter.map(|r| Dom::from_ref(&*r)).collect()),
        )
    }

    pub(crate) fn new_simple_list_slice(
        cx: &mut JSContext,
        window: &Window,
        slice: &[&Node],
    ) -> DomRoot<NodeList> {
        NodeList::new(
            cx,
            window,
            NodeListType::Simple(slice.iter().map(|r| Dom::from_ref(*r)).collect()),
        )
    }

    /// Sanderling: construct a static `NodeList` directly from an already-collected
    /// `Vec<Dom<Node>>` without per-element `DomRoot` rooting/unrooting.
    /// Caller must ensure every node in `nodes` remains reachable across `reflect_dom_object`.
    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    pub(crate) fn new_simple_list_unrooted(
        cx: &mut JSContext,
        window: &Window,
        nodes: Vec<Dom<Node>>,
    ) -> DomRoot<NodeList> {
        NodeList::new(cx, window, NodeListType::Simple(nodes))
    }

    pub(crate) fn new_child_list(
        cx: &mut JSContext,
        window: &Window,
        node: &Node,
    ) -> DomRoot<NodeList> {
        NodeList::new(cx, window, NodeListType::Children(ChildrenList::new(node)))
    }

    pub(crate) fn new_labels_list(
        cx: &mut JSContext,
        window: &Window,
        element: &HTMLElement,
    ) -> DomRoot<NodeList> {
        NodeList::new(cx, window, NodeListType::Labels(LabelsList::new(element)))
    }

    pub(crate) fn new_elements_by_name_list(
        cx: &mut JSContext,
        window: &Window,
        document: &Document,
        name: DOMString,
    ) -> DomRoot<NodeList> {
        NodeList::new(
            cx,
            window,
            NodeListType::ElementsByName(ElementsByNameList::new(document, name)),
        )
    }

    pub(crate) fn empty(cx: &mut JSContext, window: &Window) -> DomRoot<NodeList> {
        NodeList::new(cx, window, NodeListType::Simple(vec![]))
    }
}

impl NodeListMethods<crate::DomTypeHolder> for NodeList {
    /// <https://dom.spec.whatwg.org/#dom-nodelist-length>
    fn Length(&self, no_gc: &NoGC) -> u32 {
        match self.list_type {
            NodeListType::Simple(ref elems) => elems.len() as u32,
            NodeListType::Children(ref list) => list.len(),
            NodeListType::Labels(ref list) => list.len(no_gc),
            NodeListType::Radio(ref list) => list.len(),
            NodeListType::ElementsByName(ref list) => list.len(),
        }
    }

    /// <https://dom.spec.whatwg.org/#dom-nodelist-item>
    fn Item(&self, no_gc: &NoGC, index: u32) -> Option<DomRoot<Node>> {
        self.item_unrooted(no_gc, index)
            .map(|item| item.as_rooted())
    }

    /// <https://dom.spec.whatwg.org/#dom-nodelist-item>
    fn IndexedGetter(&self, no_gc: &NoGC, index: u32) -> Option<DomRoot<Node>> {
        self.Item(no_gc, index)
    }
}

impl NodeList {
    pub(crate) fn as_children_list(&self) -> &ChildrenList {
        if let NodeListType::Children(ref list) = self.list_type {
            list
        } else {
            panic!("called as_children_list() on a non-children node list")
        }
    }

    pub(crate) fn item_unrooted<'a>(
        &'a self,
        no_gc: &'a NoGC,
        index: u32,
    ) -> Option<UnrootedDom<'a, Node>> {
        match self.list_type {
            NodeListType::Simple(ref elems) => elems
                .get(index as usize)
                .map(|node| node.as_unrooted(no_gc)),
            NodeListType::Children(ref list) => list.item(no_gc, index),
            NodeListType::Labels(ref list) => list.item(no_gc, index),
            NodeListType::Radio(ref list) => list.item(no_gc, index),
            NodeListType::ElementsByName(ref list) => list.item(no_gc, index),
        }
    }

    pub(crate) fn iter<'a>(
        &'a self,
        no_gc: &'a NoGC,
    ) -> impl Iterator<Item = UnrootedDom<'a, Node>> {
        let len = self.Length(no_gc);
        // There is room for optimization here in non-simple cases,
        // as calling Item repeatedly on a live list can involve redundant work.
        (0..len).flat_map(move |i| self.item_unrooted(no_gc, i))
    }
}

#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct ChildrenList {
    node: Dom<Node>,
    /// Sanderling: cursor into the doubly-linked child list instead of materializing and
    /// discarding a full `Vec<Dom<Node>>` on every child mutation.
    cached_cursor_node: MutNullableDom<Node>,
    cached_cursor_index: Cell<Option<u32>>,
}

impl ChildrenList {
    pub(crate) fn new(node: &Node) -> ChildrenList {
        ChildrenList {
            node: Dom::from_ref(node),
            cached_cursor_node: MutNullableDom::new(None),
            cached_cursor_index: Cell::new(None),
        }
    }

    pub(crate) fn len(&self) -> u32 {
        self.node.children_count()
    }

    pub(crate) fn item<'a>(&self, no_gc: &'a NoGC, index: u32) -> Option<UnrootedDom<'a, Node>> {
        let len = self.len();
        if index >= len {
            return None;
        }

        let dist_from_start = index;
        let dist_from_end = (len - 1) - index;

        let result = if let Some(cursor_node) = self.cached_cursor_node.get_unrooted(no_gc) &&
            let Some(cached_index) = self.cached_cursor_index.get()
        {
            if cached_index == index {
                return Some(cursor_node);
            }
            let dist_from_cursor = index.abs_diff(cached_index);
            if dist_from_cursor <= dist_from_start && dist_from_cursor <= dist_from_end {
                if cached_index < index {
                    cursor_node
                        .following_siblings_unrooted(no_gc)
                        .nth((index - (cached_index + 1)) as usize)
                } else {
                    cursor_node
                        .preceding_siblings_unrooted(no_gc)
                        .nth((cached_index - (index + 1)) as usize)
                }
            } else if dist_from_end < dist_from_start {
                self.node.get_last_child_unrooted(no_gc).and_then(|last| {
                    last.inclusively_preceding_siblings_unrooted(no_gc)
                        .nth(dist_from_end as usize)
                })
            } else {
                self.node.children_unrooted(no_gc).nth(index as usize)
            }
        } else if dist_from_end < dist_from_start {
            self.node.get_last_child_unrooted(no_gc).and_then(|last| {
                last.inclusively_preceding_siblings_unrooted(no_gc)
                    .nth(dist_from_end as usize)
            })
        } else {
            self.node.children_unrooted(no_gc).nth(index as usize)
        };

        if let Some(ref node) = result {
            self.cached_cursor_node.set(Some(node));
            self.cached_cursor_index.set(Some(index));
        }
        result
    }

    pub(crate) fn children_changed(&self, no_gc: &NoGC, mutation: &ChildrenMutation) {
        match mutation {
            ChildrenMutation::Append { prev } => {
                if prev.get_parent_node_unrooted(no_gc).as_deref() != Some(&self.node) {
                    self.cached_cursor_node.set(None);
                    self.cached_cursor_index.set(None);
                }
                // Appending after the end leaves all existing child indices unchanged.
            },
            ChildrenMutation::Prepend { next } => {
                if let Some(idx) = self.cached_cursor_index.get() {
                    if next.get_parent_node_unrooted(no_gc).as_deref() != Some(&self.node) {
                        self.cached_cursor_node.set(None);
                        self.cached_cursor_index.set(None);
                        return;
                    }
                    let added = next.preceding_siblings_unrooted(no_gc).count() as u32;
                    self.cached_cursor_index.set(Some(idx + added));
                }
            },
            ChildrenMutation::Insert { .. } |
            ChildrenMutation::Replace { .. } |
            ChildrenMutation::ReplaceAll => {
                self.cached_cursor_node.set(None);
                self.cached_cursor_index.set(None);
            },
            ChildrenMutation::ChangeText => {},
        }
    }
}

// Labels lists: There might be room for performance optimization
// analogous to the ChildrenMutation case of a children list,
// in which we can keep information from an older access live
// if we know nothing has happened that would change it.
// However, label relationships can happen from further away
// in the DOM than parent-child relationships, so it's not as simple,
// and it's possible that tracking label moves would end up no faster
// than recalculating labels.
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct LabelsList {
    element: Dom<HTMLElement>,
}

impl LabelsList {
    pub(crate) fn new(element: &HTMLElement) -> LabelsList {
        LabelsList {
            element: Dom::from_ref(element),
        }
    }

    pub(crate) fn len(&self, no_gc: &NoGC) -> u32 {
        self.element.labels_count(no_gc)
    }

    pub(crate) fn item<'a>(&self, no_gc: &'a NoGC, index: u32) -> Option<UnrootedDom<'a, Node>> {
        self.element.label_at(no_gc, index)
    }
}

// Radio node lists: There is room for performance improvement here;
// a form is already aware of changes to its set of controls,
// so a radio list can cache and cache-invalidate its contents
// just by hooking into what the form already knows without a
// separate mutation observer. FIXME #25482
#[derive(Clone, Copy, JSTraceable, MallocSizeOf)]
pub(crate) enum RadioListMode {
    ControlsExceptImageInputs,
    Images,
}

#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct RadioList {
    form: Dom<HTMLFormElement>,
    mode: RadioListMode,
    #[no_trace]
    name: Atom,
}

impl RadioList {
    pub(crate) fn new(form: &HTMLFormElement, mode: RadioListMode, name: Atom) -> RadioList {
        RadioList {
            form: Dom::from_ref(form),
            mode,
            name,
        }
    }

    pub(crate) fn len(&self) -> u32 {
        self.form.count_for_radio_list(self.mode, &self.name)
    }

    pub(crate) fn item<'a>(&self, no_gc: &'a NoGC, index: u32) -> Option<UnrootedDom<'a, Node>> {
        self.form
            .nth_for_radio_list(no_gc, index, self.mode, &self.name)
    }
}

#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct ElementsByNameList {
    document: Dom<Document>,
    name: TracedDOMString,
}

impl ElementsByNameList {
    pub(crate) fn new(document: &Document, name: DOMString) -> ElementsByNameList {
        ElementsByNameList {
            document: Dom::from_ref(document),
            name: name.traced(),
        }
    }

    pub(crate) fn len(&self) -> u32 {
        self.document.elements_by_name_count(&self.name)
    }

    pub(crate) fn item<'a>(&'a self, no_gc: &'a NoGC, index: u32) -> Option<UnrootedDom<'a, Node>> {
        self.document
            .elements_by_name_iter(no_gc, &self.name)
            .nth(index as usize)
    }
}
