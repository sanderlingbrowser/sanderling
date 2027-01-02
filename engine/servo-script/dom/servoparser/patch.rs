/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: `<template for>`, whose content replaces what another part of the page has marked
//! with `<?start name>` and `<?end>`, or goes to where `<?marker name>` is.
//!
//! <https://html.spec.whatwg.org/multipage/#attr-template-for>

#![cfg_attr(crown, expect(crown::unrooted_must_root))]

use std::cell::Cell;
use std::rc::Rc;

use js::context::JSContext;
use script_bindings::cell::DomRefCell;

use crate::dom::bindings::codegen::Bindings::DocumentBinding::DocumentMethods;
use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot, MutNullableDom};
use crate::dom::iterators::ShadowIncluding;
use crate::dom::node::{Node, NodeTraits};
use crate::dom::processinginstruction::ProcessingInstruction;

thread_local! {
    /// Counts how often a processing instruction was put somewhere or changed.
    static MARKER_CHANGES: Cell<u64> = const { Cell::new(0) };
}

/// A processing instruction is somewhere else now, or has other data.
pub(crate) fn note_marker_change() {
    MARKER_CHANGES.with(|changes| changes.set(changes.get() + 1));
}

fn is_marker(node: &Node, target: &str) -> bool {
    node.downcast::<ProcessingInstruction>()
        .is_some_and(|instruction| *instruction.target().str() == *target)
}

/// What the content of an open `<template for>` replaces.
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct Patch {
    parent: Dom<Node>,
    /// The `<?start>`, if there is one.
    start: Option<Dom<Node>>,
    /// The `<?end>` or the `<?marker>`. Without one, the content goes to the end.
    end: Option<Dom<Node>>,
}

impl Patch {
    fn at(marker: &Node) -> Option<Self> {
        let parent = marker.GetParentNode()?.as_traced();
        if !is_marker(marker, "start") {
            return Some(Self {
                parent,
                start: None,
                end: Some(Dom::from_ref(marker)),
            });
        }
        let mut open = 0;
        let mut next = marker.GetNextSibling();
        while let Some(sibling) = next {
            if is_marker(&sibling, "start") {
                open += 1;
            } else if is_marker(&sibling, "end") {
                if open == 0 {
                    next = Some(sibling);
                    break;
                }
                open -= 1;
            }
            next = sibling.GetNextSibling();
        }
        Some(Self {
            parent,
            start: Some(Dom::from_ref(marker)),
            end: next.map(|end| end.as_traced()),
        })
    }

    fn has(&self, node: &Node) -> bool {
        node.GetParentNode().as_deref() == Some(&*self.parent)
    }

    /// The parent of the next node, and what that goes before.
    pub(crate) fn place(&self) -> (DomRoot<Node>, Option<DomRoot<Node>>) {
        let before = self.end.as_ref().filter(|end| self.has(end));
        (self.parent.as_rooted(), before.map(|end| end.as_rooted()))
    }

    /// What a script does meanwhile must not free these.
    fn root(&self) -> [Option<DomRoot<Node>>; 3] {
        [Some(&self.parent), self.start.as_ref(), self.end.as_ref()]
            .map(|node| node.map(|node| node.as_rooted()))
    }

    /// Takes away what was there before. The patch has to be somewhere where it is traced.
    pub(crate) fn clear(&self, cx: &mut JSContext) {
        let _roots = self.root();
        let Some(start) = &self.start else {
            return;
        };
        rooted_vec!(let mut old);
        let mut next = start.GetNextSibling();
        while let Some(node) = next {
            if self.end.as_ref().is_some_and(|end| **end == *node) {
                break;
            }
            next = node.GetNextSibling();
            old.push(Dom::from_ref(&*node));
        }
        // Frames can notice that they go, but must not write into the page now.
        let document = self.parent.owner_document();
        document.increment_throw_on_dynamic_markup_insertion_counter();
        for node in old.iter() {
            if self.has(node) {
                node.remove_self(cx);
            }
        }
        document.decrement_throw_on_dynamic_markup_insertion_counter();
    }

    /// Everything is there, so the markers can go.
    pub(crate) fn finish(&self, cx: &mut JSContext) {
        let _roots = self.root();
        for marker in [&self.start, &self.end].into_iter().flatten() {
            if self.has(marker) {
                marker.remove_self(cx);
            }
        }
    }
}

#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct Marker {
    name: String,
    node: Dom<Node>,
}

/// Remembers which markers there are, as a page can have thousands of patches.
#[derive(Default, JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct Markers {
    scope: MutNullableDom<Node>,
    changes: Cell<u64>,
    /// Sorted by name, and those with the same one as they are in the tree.
    known: DomRefCell<Vec<Marker>>,
}

impl Markers {
    fn find(&self, cx: &JSContext, scope: &Node, name: &str) -> Option<DomRoot<Node>> {
        let changes = MARKER_CHANGES.with(Cell::get);
        if self.changes.get() != changes || self.scope.get().as_deref() != Some(scope) {
            let mut known = self.known.borrow_mut();
            known.clear();
            for node in scope.traverse_preorder_unrooted(cx.no_gc(), ShadowIncluding::No) {
                let Some(instruction) = node.downcast::<ProcessingInstruction>() else {
                    continue;
                };
                if !matches!(&*instruction.target().str(), "start" | "marker") {
                    continue;
                }
                if let Some(name) = instruction.attribute("name") {
                    known.push(Marker {
                        name,
                        node: Dom::from_ref(&*node),
                    });
                }
            }
            known.sort_by(|a, b| a.name.cmp(&b.name));
            self.scope.set(Some(scope));
            self.changes.set(changes);
        }
        let known = self.known.borrow();
        let first = known.partition_point(|marker| *marker.name < *name);
        known[first..]
            .iter()
            .take_while(|marker| marker.name == name)
            .find(|marker| scope.is_ancestor_of(&marker.node))
            .map(|marker| marker.node.as_rooted())
    }

    /// Looks for the marker with this name, from where the template would be.
    pub(crate) fn find_patch(
        &self,
        cx: &JSContext,
        intended_parent: &Node,
        is_fragment: bool,
        name: &str,
    ) -> Option<Rc<Patch>> {
        if name.is_empty() {
            return None;
        }
        // What is right in the body can also patch the head.
        let html_element = intended_parent.GetParentNode().filter(|_| {
            !is_fragment &&
                intended_parent
                    .owner_document()
                    .GetBody()
                    .is_some_and(|body| *body.upcast::<Node>() == *intended_parent)
        });
        let scope = html_element.as_deref().unwrap_or(intended_parent);
        let marker = self.find(cx, scope, name)?;
        Patch::at(&marker).map(Rc::new)
    }
}

/// The patches of a parser that makes its nodes at once.
#[derive(Default, JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(super) struct Patches {
    /// Whether there are any, so that asking costs nothing on other pages.
    is_any_open: Cell<bool>,
    open: DomRefCell<Vec<OpenPatch>>,
    pub(super) markers: Markers,
}

#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct OpenPatch {
    template: Dom<Node>,
    /// The content of the template, which stays empty.
    content: Dom<Node>,
    #[conditional_malloc_size_of]
    patch: Rc<Patch>,
}

impl Patches {
    #[inline]
    pub(super) fn is_any_open(&self) -> bool {
        self.is_any_open.get()
    }

    pub(super) fn open(&self, template: &Node, content: &Node, patch: Rc<Patch>) {
        self.open.borrow_mut().push(OpenPatch {
            template: Dom::from_ref(template),
            content: Dom::from_ref(content),
            patch,
        });
        self.is_any_open.set(true);
    }

    /// Where things go that are meant for the content of this template.
    pub(super) fn of_content(&self, content: &Node) -> Option<Rc<Patch>> {
        self.open
            .borrow()
            .iter()
            .rev()
            .find(|open| *open.content == *content)
            .map(|open| open.patch.clone())
    }

    pub(super) fn close(&self, template: &Node) -> Option<Rc<Patch>> {
        let mut open = self.open.borrow_mut();
        let position = open.iter().rposition(|open| *open.template == *template)?;
        let closed = open.remove(position);
        self.is_any_open.set(!open.is_empty());
        Some(closed.patch)
    }
}
