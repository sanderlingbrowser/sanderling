/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;

use dom_struct::dom_struct;
use html5ever::{LocalName, QualName, local_name, namespace_url, ns};
use js::context::{JSContext, NoGC};
use malloc_size_of::MallocSizeOf;
use script_bindings::dom::UnrootedDom;
use script_bindings::domstring::TracedDOMString;
use script_bindings::reflector::{Reflector, reflect_dom_object};
use style::context::QuirksMode;
use style::str::split_html_space_chars;
use stylo_atoms::Atom;

use crate::dom::ChildrenMutation;
use crate::dom::bindings::codegen::Bindings::HTMLCollectionBinding::HTMLCollectionMethods;
use crate::dom::bindings::domname::namespace_from_domstring;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot, MutNullableDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::bindings::trace::JSTraceable;
use crate::dom::element::Element;
use crate::dom::element::element::subtree_filter_bits;
use crate::dom::iterators::ShadowIncluding;
use crate::dom::node::{Node, NodeTraits};
use crate::dom::window::Window;

thread_local! {
    /// How often an element has got or lost its place in a tree, in any document of this thread.
    static MOVED_ELEMENTS: Cell<u64> = const { Cell::new(0) };
}

/// Changed for Sanderling: `child` gets or loses its parent.
pub(crate) fn note_moved_child(child: &Node) {
    if child.is::<Element>() {
        MOVED_ELEMENTS.set(MOVED_ELEMENTS.get() + 1);
    }
}

pub(crate) trait CollectionFilter: JSTraceable + MallocSizeOf {
    fn filter<'a>(&self, elem: &'a Element, root: &'a Node) -> bool;

    /// Changed for Sanderling: whether only the names of elements and their places in the tree
    /// count, and not their attributes or texts. Such a collection keeps what it has found when
    /// something else changes, for example while a script gives each of its elements a new text.
    /// Starting over each time made that take time with the square of their number.
    fn is_about_places(&self) -> bool {
        false
    }

    /// Changed for Sanderling: whether `elem` or something below it may pass the filter. If not, the
    /// collection skips all of it. See [`Element::subtree_may_have`].
    fn subtree_may_pass(&self, _elem: &Element) -> bool {
        true
    }
}

/// Alternative to [`CollectionFilter`] that provides elements directly via
/// a custom iterator, rather than filtering a tree traversal. This is more
/// efficient when the collection's elements can be enumerated directly
/// (e.g. `selectedOptions` iterating only the select's list of options).
pub(crate) trait CollectionSource: JSTraceable + MallocSizeOf {
    fn iter<'b>(
        &'b self,
        no_gc: &'b NoGC,
        root: &'b Node,
    ) -> Box<dyn Iterator<Item = UnrootedDom<'b, Element>> + 'b>;
}

/// How a collection enumerates its elements.
#[derive(JSTraceable, MallocSizeOf)]
enum CollectionKind {
    /// Filter elements from a subtree traversal of the root node.
    Filter(Box<dyn CollectionFilter>),
    /// Provide elements directly via a custom iterator.
    Source(Box<dyn CollectionSource>),
    /// Sanderling: direct element children of `root`, maintained directly by
    /// `Node::children_changed` without walking descendants or global invalidation.
    Children,
}

/// An optional `u32`, using `u32::MAX` to represent None.  It would be nicer
/// just to use `Option<u32>` for this, but that would produce word alignment
/// issues since `Option<u32>` uses 33 bits.
#[derive(Clone, Copy, JSTraceable, MallocSizeOf)]
struct OptionU32 {
    bits: u32,
}

impl OptionU32 {
    fn to_option(self) -> Option<u32> {
        if self.bits == u32::MAX {
            None
        } else {
            Some(self.bits)
        }
    }

    fn some(bits: u32) -> OptionU32 {
        assert_ne!(bits, u32::MAX);
        OptionU32 { bits }
    }

    fn none() -> OptionU32 {
        OptionU32 { bits: u32::MAX }
    }
}

#[dom_struct]
pub(crate) struct HTMLCollection {
    reflector_: Reflector,
    root: Dom<Node>,
    kind: CollectionKind,
    // We cache the version of the root node and all its decendents,
    // the length of the collection, and a cursor into the collection.
    // FIXME: make the cached cursor element a weak pointer
    cached_version: Cell<u64>,
    /// [`MOVED_ELEMENTS`] at that time.
    cached_moved_elements: Cell<u64>,
    cached_cursor_element: MutNullableDom<Element>,
    cached_cursor_index: Cell<OptionU32>,
    cached_length: Cell<OptionU32>,
}

impl HTMLCollection {
    fn new_inherited_with_kind(root: &Node, kind: CollectionKind) -> HTMLCollection {
        HTMLCollection {
            reflector_: Reflector::new(),
            root: Dom::from_ref(root),
            kind,
            // Default values for the cache
            cached_version: Cell::new(root.inclusive_descendants_version()),
            cached_moved_elements: Cell::new(MOVED_ELEMENTS.get()),
            cached_cursor_element: MutNullableDom::new(None),
            cached_cursor_index: Cell::new(OptionU32::none()),
            cached_length: Cell::new(OptionU32::none()),
        }
    }

    pub(crate) fn new_inherited(
        root: &Node,
        filter: Box<dyn CollectionFilter + 'static>,
    ) -> HTMLCollection {
        Self::new_inherited_with_kind(root, CollectionKind::Filter(filter))
    }

    pub(crate) fn new_inherited_with_source(
        root: &Node,
        source: Box<dyn CollectionSource + 'static>,
    ) -> HTMLCollection {
        Self::new_inherited_with_kind(root, CollectionKind::Source(source))
    }

    /// Returns a collection which is always empty.
    pub(crate) fn always_empty(
        cx: &mut js::context::JSContext,
        window: &Window,
        root: &Node,
    ) -> DomRoot<Self> {
        #[derive(JSTraceable, MallocSizeOf)]
        struct NoFilter;
        impl CollectionFilter for NoFilter {
            fn filter<'a>(&self, _: &'a Element, _: &'a Node) -> bool {
                false
            }
        }

        Self::new(cx, window, root, Box::new(NoFilter))
    }

    pub(crate) fn new(
        cx: &mut js::context::JSContext,
        window: &Window,
        root: &Node,
        filter: Box<dyn CollectionFilter + 'static>,
    ) -> DomRoot<Self> {
        reflect_dom_object(cx, Box::new(Self::new_inherited(root, filter)), window)
    }

    /// Create a new  [`HTMLCollection`] that just filters element using a static function.
    pub(crate) fn new_with_filter_fn(
        cx: &mut js::context::JSContext,
        window: &Window,
        root: &Node,
        filter_function: fn(&Element, &Node) -> bool,
    ) -> DomRoot<Self> {
        // The function *must* be static so that it never holds references to DOM objects, which
        // would cause issues with garbage collection -- since it isn't traced.
        #[derive(JSTraceable, MallocSizeOf)]
        pub(crate) struct StaticFunctionFilter(
            #[no_trace]
            #[ignore_malloc_size_of = "Static function pointer"]
            fn(&Element, &Node) -> bool,
        );
        impl CollectionFilter for StaticFunctionFilter {
            fn filter(&self, element: &Element, root: &Node) -> bool {
                (self.0)(element, root)
            }
        }
        Self::new(
            cx,
            window,
            root,
            Box::new(StaticFunctionFilter(filter_function)),
        )
    }

    pub(crate) fn create(
        cx: &mut js::context::JSContext,
        window: &Window,
        root: &Node,
        filter: Box<dyn CollectionFilter + 'static>,
    ) -> DomRoot<Self> {
        Self::new(cx, window, root, filter)
    }

    /// Create a new [`HTMLCollection`] backed by a custom element source.
    pub(crate) fn new_with_source(
        cx: &mut js::context::JSContext,
        window: &Window,
        root: &Node,
        source: Box<dyn CollectionSource + 'static>,
    ) -> DomRoot<Self> {
        reflect_dom_object(
            cx,
            Box::new(Self::new_inherited_with_source(root, source)),
            window,
        )
    }

    fn invalidate_cache(&self) {
        // Default values for the cache
        self.cached_cursor_element.set(None);
        self.cached_length.set(OptionU32::none());
        self.cached_cursor_index.set(OptionU32::none());
    }

    fn validate_cache(&self) {
        if matches!(self.kind, CollectionKind::Children) {
            // Sanderling: `CollectionKind::Children` is maintained directly by
            // `Node::children_changed` via `HTMLCollection::children_changed`.
            return;
        }
        // Clear the cache if the root version is different from our cached version
        let cached_version = self.cached_version.get();
        let curr_version = self.root.inclusive_descendants_version();
        if curr_version != cached_version {
            self.cached_version.set(curr_version);
            let moved_elements = MOVED_ELEMENTS.get();
            if self.cached_moved_elements.replace(moved_elements) == moved_elements &&
                let CollectionKind::Filter(filter) = &self.kind &&
                filter.is_about_places()
            {
                return;
            }
            self.invalidate_cache();
        }
    }

    /// Sanderling: incrementally update or invalidate the cache of a direct-child `.children`
    /// collection when direct children of `self.root` mutate.
    pub(crate) fn children_changed(&self, no_gc: &NoGC, mutation: &ChildrenMutation) {
        debug_assert!(matches!(self.kind, CollectionKind::Children));
        match mutation {
            ChildrenMutation::Append { prev } => {
                if prev.get_parent_node_unrooted(no_gc).as_deref() != Some(&self.root) {
                    self.invalidate_cache();
                    return;
                }
                if let Some(len) = self.cached_length.get().to_option() {
                    let added = prev
                        .following_siblings_unrooted(no_gc)
                        .filter(|node| node.is::<Element>())
                        .count() as u32;
                    self.cached_length.set(OptionU32::some(len + added));
                }
                // Appending after the end leaves the cached cursor element and its index valid.
            },
            ChildrenMutation::Prepend { next } => {
                let cached_len = self.cached_length.get().to_option();
                let cached_idx = self.cached_cursor_index.get().to_option();
                if cached_len.is_some() || cached_idx.is_some() {
                    if next.get_parent_node_unrooted(no_gc).as_deref() != Some(&self.root) {
                        self.invalidate_cache();
                        return;
                    }
                    let added = next
                        .preceding_siblings_unrooted(no_gc)
                        .filter(|node| node.is::<Element>())
                        .count() as u32;
                    if let Some(len) = cached_len {
                        self.cached_length.set(OptionU32::some(len + added));
                    }
                    if let Some(idx) = cached_idx {
                        self.cached_cursor_index.set(OptionU32::some(idx + added));
                    }
                }
            },
            ChildrenMutation::Insert { .. } |
            ChildrenMutation::Replace { .. } |
            ChildrenMutation::ReplaceAll => {
                self.invalidate_cache();
            },
            ChildrenMutation::ChangeText => {},
        }
    }

    fn set_cached_cursor(
        &self,
        no_gc: &NoGC,
        index: u32,
        element: Option<DomRoot<Element>>,
    ) -> Option<DomRoot<Element>> {
        if let Some(element) = element {
            self.cached_cursor_index.set(OptionU32::some(index));
            self.cached_cursor_element.set(Some(&element));
            if matches!(self.kind, CollectionKind::Filter(_)) {
                element.upcast::<Node>().fetch_next_ahead(no_gc, &self.root);
            }
            Some(element)
        } else {
            None
        }
    }

    /// <https://dom.spec.whatwg.org/#concept-getelementsbytagname>
    pub(crate) fn by_qualified_name(
        cx: &mut js::context::JSContext,
        window: &Window,
        root: &Node,
        qualified_name: LocalName,
    ) -> DomRoot<HTMLCollection> {
        // case 1
        if qualified_name == local_name!("*") {
            #[derive(JSTraceable, MallocSizeOf)]
            struct AllFilter;
            impl CollectionFilter for AllFilter {
                fn filter(&self, _elem: &Element, _root: &Node) -> bool {
                    true
                }

                fn is_about_places(&self) -> bool {
                    true
                }
            }
            return HTMLCollection::create(cx, window, root, Box::new(AllFilter));
        }

        #[derive(JSTraceable, MallocSizeOf)]
        struct HtmlDocumentFilter {
            #[no_trace]
            qualified_name: LocalName,
            #[no_trace]
            ascii_lower_qualified_name: LocalName,
            /// The bits for both names in [`Element::subtree_filter`], unless there may be a
            /// prefix in them.
            bits: Option<(u64, u64)>,
        }
        impl CollectionFilter for HtmlDocumentFilter {
            fn filter(&self, elem: &Element, root: &Node) -> bool {
                if root.is_in_html_doc() && elem.namespace() == &ns!(html) {
                    // case 2
                    HTMLCollection::match_element(elem, &self.ascii_lower_qualified_name)
                } else {
                    // case 2 and 3
                    HTMLCollection::match_element(elem, &self.qualified_name)
                }
            }

            fn is_about_places(&self) -> bool {
                true
            }

            fn subtree_may_pass(&self, elem: &Element) -> bool {
                self.bits.is_none_or(|(name, lower_name)| {
                    elem.subtree_may_have(name) || elem.subtree_may_have(lower_name)
                })
            }
        }

        let ascii_lower_qualified_name = qualified_name.to_ascii_lowercase();
        let filter = HtmlDocumentFilter {
            bits: (!qualified_name.contains(':')).then(|| {
                (
                    subtree_filter_bits(&qualified_name),
                    subtree_filter_bits(&ascii_lower_qualified_name),
                )
            }),
            ascii_lower_qualified_name,
            qualified_name,
        };
        HTMLCollection::create(cx, window, root, Box::new(filter))
    }

    fn match_element(elem: &Element, qualified_name: &LocalName) -> bool {
        match elem.prefix().as_ref() {
            None => elem.local_name() == qualified_name,
            Some(prefix) => {
                qualified_name.starts_with(&**prefix) &&
                    qualified_name.find(':') == Some(prefix.len()) &&
                    qualified_name.ends_with(&**elem.local_name())
            },
        }
    }

    pub(crate) fn by_tag_name_ns(
        cx: &mut js::context::JSContext,
        window: &Window,
        root: &Node,
        tag: DOMString,
        maybe_ns: Option<DOMString>,
    ) -> DomRoot<HTMLCollection> {
        let local = LocalName::from(tag);
        let ns = namespace_from_domstring(maybe_ns);
        let qname = QualName::new(None, ns, local);
        HTMLCollection::by_qual_tag_name(cx, window, root, qname)
    }

    pub(crate) fn by_qual_tag_name(
        cx: &mut js::context::JSContext,
        window: &Window,
        root: &Node,
        qname: QualName,
    ) -> DomRoot<HTMLCollection> {
        #[derive(JSTraceable, MallocSizeOf)]
        struct TagNameNSFilter {
            #[no_trace]
            qname: QualName,
        }
        impl CollectionFilter for TagNameNSFilter {
            fn filter(&self, elem: &Element, _root: &Node) -> bool {
                ((self.qname.ns == namespace_url!("*")) || (self.qname.ns == *elem.namespace())) &&
                    ((self.qname.local == local_name!("*")) ||
                        (self.qname.local == *elem.local_name()))
            }

            fn is_about_places(&self) -> bool {
                true
            }

            fn subtree_may_pass(&self, elem: &Element) -> bool {
                self.qname.local == local_name!("*") ||
                    elem.subtree_may_have(subtree_filter_bits(&self.qname.local))
            }
        }
        let filter = TagNameNSFilter { qname };
        HTMLCollection::create(cx, window, root, Box::new(filter))
    }

    pub(crate) fn by_class_name(
        cx: &mut js::context::JSContext,
        window: &Window,
        root: &Node,
        classes: DOMString,
    ) -> DomRoot<HTMLCollection> {
        let class_atoms = split_html_space_chars(&classes.str())
            .map(Atom::from)
            .collect();
        HTMLCollection::by_atomic_class_name(cx, window, root, class_atoms)
    }

    pub(crate) fn by_atomic_class_name(
        cx: &mut js::context::JSContext,
        window: &Window,
        root: &Node,
        classes: Vec<Atom>,
    ) -> DomRoot<HTMLCollection> {
        #[derive(JSTraceable, MallocSizeOf)]
        struct ClassNameFilter {
            #[no_trace]
            classes: Vec<Atom>,
            /// The bits for the classes in [`Element::subtree_filter`].
            bits: u64,
        }
        impl CollectionFilter for ClassNameFilter {
            fn filter(&self, elem: &Element, _root: &Node) -> bool {
                let case_sensitivity = elem
                    .owner_document()
                    .quirks_mode()
                    .classes_and_ids_case_sensitivity();

                self.classes
                    .iter()
                    .all(|class| elem.has_class(class, case_sensitivity))
            }

            fn subtree_may_pass(&self, elem: &Element) -> bool {
                // In quirks mode the case of a class does not matter, but it does in the filter.
                elem.subtree_may_have(self.bits) ||
                    elem.owner_document().quirks_mode() == QuirksMode::Quirks
            }
        }

        if classes.is_empty() {
            return HTMLCollection::always_empty(cx, window, root);
        }

        let bits = classes
            .iter()
            .fold(0, |bits, class| bits | subtree_filter_bits(class));
        let filter = ClassNameFilter { classes, bits };
        HTMLCollection::create(cx, window, root, Box::new(filter))
    }

    /// Sanderling: construct a direct-child `HTMLCollection` for `Node::children_collection`.
    pub(crate) fn new_children(
        cx: &mut js::context::JSContext,
        window: &Window,
        root: &Node,
    ) -> DomRoot<HTMLCollection> {
        reflect_dom_object(
            cx,
            Box::new(Self::new_inherited_with_kind(root, CollectionKind::Children)),
            window,
        )
    }

    /// Iterate forwards from a node, filtering by a [`CollectionFilter`].
    /// Only usable with filter-based collections for cursor optimization.
    fn filter_iter_after<'b>(
        &'b self,
        no_gc: &'b NoGC,
        after: &'b Node,
        filter: &'b (dyn CollectionFilter + 'static),
    ) -> impl Iterator<Item = UnrootedDom<'b, Element>> + 'b {
        let mut nodes = after.following_nodes_unrooted(no_gc, &self.root, ShadowIncluding::No);
        let mut skip_children = false;
        std::iter::from_fn(move || {
            loop {
                let node = if skip_children {
                    nodes.next_skipping_children()
                } else {
                    nodes.next()
                }?;
                let element = UnrootedDom::downcast::<Element>(node);
                skip_children = element
                    .as_ref()
                    .is_some_and(|element| !filter.subtree_may_pass(element));
                if !skip_children &&
                    let Some(element) = element &&
                    filter.filter(&element, &self.root)
                {
                    return Some(element);
                }
            }
        })
    }

    /// Iterate backwards from a node, filtering by a [`CollectionFilter`].
    /// Only usable with filter-based collections for cursor optimization.
    fn filter_iter_before<'a, 'b>(
        &'a self,
        no_gc: &'b NoGC,
        before: &'a Node,
        filter: &'a (dyn CollectionFilter + 'static),
    ) -> impl Iterator<Item = UnrootedDom<'b, Element>> + 'a
    where
        'b: 'a,
    {
        before
            .preceding_nodes_unrooted(no_gc, &self.root)
            .filter_map(UnrootedDom::downcast)
            .filter(move |element| filter.filter(element, &self.root))
    }

    pub(crate) fn elements_iter<'b>(
        &'b self,
        no_gc: &'b NoGC,
    ) -> Box<dyn Iterator<Item = UnrootedDom<'b, Element>> + 'b> {
        match &self.kind {
            CollectionKind::Filter(filter) => {
                Box::new(self.filter_iter_after(no_gc, &self.root, filter.as_ref()))
            },
            CollectionKind::Source(source) => source.iter(no_gc, &self.root),
            CollectionKind::Children => Box::new(self.root.child_elements_unrooted(no_gc)),
        }
    }

    pub(crate) fn root_node(&self) -> DomRoot<Node> {
        DomRoot::from_ref(&self.root)
    }
}

impl HTMLCollectionMethods<crate::DomTypeHolder> for HTMLCollection {
    /// <https://dom.spec.whatwg.org/#dom-htmlcollection-length>
    fn Length(&self, cx: &JSContext) -> u32 {
        self.validate_cache();

        if let Some(cached_length) = self.cached_length.get().to_option() {
            // Cache hit
            cached_length
        } else {
            // Cache miss, calculate the length
            let length = match &self.kind {
                CollectionKind::Children => {
                    self.root.child_elements_unrooted(cx.no_gc()).count() as u32
                },
                _ => self.elements_iter(cx.no_gc()).count() as u32,
            };
            self.cached_length.set(OptionU32::some(length));
            length
        }
    }

    /// <https://dom.spec.whatwg.org/#dom-htmlcollection-item>
    fn Item(&self, cx: &JSContext, index: u32) -> Option<DomRoot<Element>> {
        self.validate_cache();

        let cached_length = self.cached_length.get().to_option();
        if cached_length.is_some_and(|len| index >= len) {
            return None;
        }

        let no_gc = cx.no_gc();
        if let CollectionKind::Children = self.kind {
            let dist_from_start = index;
            let dist_from_end = cached_length.map(|len| (len - 1) - index);
            if let Some(cursor_el) = self.cached_cursor_element.get_unrooted(no_gc) &&
                let Some(cached_index) = self.cached_cursor_index.get().to_option()
            {
                if cached_index == index {
                    return Some(cursor_el.as_rooted());
                }
                let dist_from_cursor = index.abs_diff(cached_index);
                if dist_from_cursor <= dist_from_start &&
                    dist_from_end.is_none_or(|d| dist_from_cursor <= d)
                {
                    let node = UnrootedDom::upcast::<Node>(cursor_el);
                    let found = if cached_index < index {
                        let offset = index - (cached_index + 1);
                        node.following_siblings_unrooted(no_gc)
                            .filter_map(UnrootedDom::downcast::<Element>)
                            .nth(offset as usize)
                            .map(|el| el.as_rooted())
                    } else {
                        let offset = cached_index - (index + 1);
                        node.preceding_siblings_unrooted(no_gc)
                            .filter_map(UnrootedDom::downcast::<Element>)
                            .nth(offset as usize)
                            .map(|el| el.as_rooted())
                    };
                    return self.set_cached_cursor(no_gc, index, found);
                }
            }

            let found = if let Some(from_end) = dist_from_end &&
                from_end < dist_from_start
            {
                self.root.get_last_child_unrooted(no_gc).and_then(|last| {
                    last.inclusively_preceding_siblings_unrooted(no_gc)
                        .filter_map(UnrootedDom::downcast::<Element>)
                        .nth(from_end as usize)
                        .map(|el| el.as_rooted())
                })
            } else {
                self.root
                    .child_elements_unrooted(no_gc)
                    .nth(index as usize)
                    .map(|el| el.as_rooted())
            };
            return self.set_cached_cursor(no_gc, index, found);
        }

        if let Some(element) = self.cached_cursor_element.get() {
            // Cache hit, the cursor element is set
            if let Some(cached_index) = self.cached_cursor_index.get().to_option() {
                if cached_index == index {
                    // The cursor is the element we're looking for.
                    return Some(element);
                }

                // Cursor-relative traversal is only possible for filter-based
                // collections, where elements follow tree order.
                if let CollectionKind::Filter(ref filter) = self.kind {
                    let node: DomRoot<Node> = DomRoot::upcast(element);
                    return if cached_index < index {
                        // Iterate forwards from the cursor.
                        let offset = index - (cached_index + 1);
                        self.set_cached_cursor(
                            no_gc,
                            index,
                            self.filter_iter_after(no_gc, &node, filter.as_ref())
                                .nth(offset as usize)
                                .map(|node| node.as_rooted()),
                        )
                    } else {
                        // Iterate backwards from the cursor.
                        let offset = cached_index - (index + 1);
                        self.set_cached_cursor(
                            no_gc,
                            index,
                            self.filter_iter_before(no_gc, &node, filter.as_ref())
                                .nth(offset as usize)
                                .map(|node| node.as_rooted()),
                        )
                    };
                }
            }
        }

        // Cache miss or source-based collection: iterate from the beginning.
        self.set_cached_cursor(
            no_gc,
            index,
            self.elements_iter(no_gc)
                .nth(index as usize)
                .map(|node| node.as_rooted()),
        )
    }

    /// <https://dom.spec.whatwg.org/#dom-htmlcollection-nameditem>
    fn NamedItem(&self, cx: &JSContext, key: DOMString) -> Option<DomRoot<Element>> {
        // Step 1.
        if key.is_empty() {
            return None;
        }

        let key = Atom::from(key);

        // Step 2.
        self.elements_iter(cx.no_gc())
            .find(|elem| {
                elem.get_id().is_some_and(|id| id == key) ||
                    (elem.namespace() == &ns!(html) &&
                        elem.get_name().is_some_and(|id| id == key))
            })
            .map(|node| node.as_rooted())
    }

    /// <https://dom.spec.whatwg.org/#dom-htmlcollection-item>
    fn IndexedGetter(&self, cx: &JSContext, index: u32) -> Option<DomRoot<Element>> {
        self.Item(cx, index)
    }

    // check-tidy: no specs after this line
    fn NamedGetter(&self, cx: &JSContext, name: DOMString) -> Option<DomRoot<Element>> {
        self.NamedItem(cx, name)
    }

    /// <https://dom.spec.whatwg.org/#interface-htmlcollection>
    fn SupportedPropertyNames(&self, no_gc: &NoGC) -> Vec<DOMString> {
        // Step 1
        let mut result = vec![];

        // Step 2
        for elem in self.elements_iter(no_gc) {
            // Step 2.1
            if let Some(id_atom) = elem.get_id() {
                let id_str = TracedDOMString::from(id_atom).root();
                if !result.contains(&id_str) {
                    result.push(id_str);
                }
            }
            // Step 2.2
            if *elem.namespace() == ns!(html) &&
                let Some(name_atom) = elem.get_name()
            {
                let name_str = TracedDOMString::from(name_atom).root();
                if !result.contains(&name_str) {
                    result.push(name_str)
                }
            }
        }

        // Step 3
        result
    }
}
