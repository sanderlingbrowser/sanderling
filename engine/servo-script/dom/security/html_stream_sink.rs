/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: what the parser of `streamHTML()` and its relatives puts into the page.
//!
//! The new nodes go right into the page, so they are sanitized before they exist: the parser only
//! holds an [`Item`] for each, and makes the node when it knows its parent. What the sanitizer
//! removes, and all that is in it, is never made.

#![cfg_attr(crown, expect(crown::unrooted_must_root))]

use std::borrow::Cow;
use std::cell::Cell;
use std::mem;
use std::rc::Rc;

use html5ever::tendril::StrTendril;
use html5ever::tree_builder::{ElementFlags, NodeOrText, QuirksMode, TreeSink};
use html5ever::{Attribute, ExpandedName, QualName, local_name, ns};
use js::context::JSContext;
use script_bindings::cell::DomRefCell;
use script_bindings::script_runtime::temp_cx;
use style::context::QuirksMode as StyleQuirksMode;

use crate::dom::bindings::codegen::Bindings::HTMLTemplateElementBinding::HTMLTemplateElementMethods;
use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::root::{Dom, DomRoot, MutNullableDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::characterdata::CharacterData;
use crate::dom::comment::Comment;
use crate::dom::customelementregistry::{
    CustomElementReactionStack, CustomElementRegistry, NullRegistry, RegistryState,
};
use crate::dom::document::Document;
use crate::dom::documenttype::DocumentType;
use crate::dom::documentfragment::DocumentFragment;
use crate::dom::element::create::create_element_for;
use crate::dom::element::{CustomElementCreationMode, Element, ElementCreator};
use crate::dom::html::htmlformelement::{FormControlElementHelpers, HTMLFormElement};
use crate::dom::html::htmlscriptelement::HTMLScriptElement;
use crate::dom::html::htmltemplateelement::HTMLTemplateElement;
use crate::dom::htmlstreamparser::HTMLStreamParser;
use crate::dom::iterators::ShadowIncluding;
use crate::dom::node::virtualmethods::vtable_for;
use crate::dom::node::{Node, NodeTraits};
use crate::dom::processinginstruction::ProcessingInstruction;
use crate::dom::sanitizer::{Sanitizer, Verdict, is_script};
use crate::dom::servoparser::attach_declarative_shadow_inner;
use crate::dom::servoparser::patch::{Markers, Patch};
use crate::dom::shadowroot::ShadowRoot;
use crate::dom::svg::svgscriptelement::SVGScriptElement;
use crate::dom::svg::svgstyleelement::SVGStyleElement;
use crate::dom::text::Text;
use crate::dom::types::{HTMLElement, HTMLOptionElement};

/// What stands for a node in the parser.
#[derive(JSTraceable)]
pub(crate) struct Item {
    /// Empty if this is no element.
    #[no_trace]
    name: QualName,
    /// Whether this is an `<annotation-xml>` with HTML in it.
    is_integration_point: bool,
    state: DomRefCell<State>,
}

pub(crate) type Handle = Rc<Item>;

#[derive(JSTraceable)]
enum State {
    /// The document that the specification has for the parser. Nothing is put into it.
    Document,
    /// The `html` element in it: the children of this one go to where the page wants them.
    Root,
    /// The content of a `<template>`.
    ContentOf(Handle),
    New(#[no_trace] Box<New>),
    Made(Dom<Node>),
    /// A `<template for>`.
    Patch(Rc<Patch>),
    /// Also everything in it. The spot is where it would be.
    Removed(Spot),
    /// Only its children are there.
    Replaced(Spot, Vec<Dom<Node>>),
}

enum New {
    Element {
        attributes: Vec<Attribute>,
        had_duplicate_attributes: bool,
        line: u64,
    },
    Comment(String),
    Instruction {
        target: String,
        data: String,
    },
}

/// A place in the page that a removed or replaced element had.
#[derive(Clone, JSTraceable)]
enum Spot {
    Nowhere,
    Root,
    EndOf(Dom<Node>),
    Before {
        sibling: Dom<Node>,
        parent: Dom<Node>,
    },
    In(Rc<Patch>),
}

/// A place as the parser names it.
#[derive(Clone, JSTraceable)]
enum Location {
    EndOf(Handle),
    /// If the table is in no tree, then at the end of the other one.
    BeforeTable(Handle, Handle),
}

impl Location {
    fn is(&self, other: &Location) -> bool {
        match (self, other) {
            (Self::EndOf(a), Self::EndOf(b)) => Rc::ptr_eq(a, b),
            (Self::BeforeTable(a, b), Self::BeforeTable(c, d)) => {
                Rc::ptr_eq(a, c) && Rc::ptr_eq(b, d)
            },
            _ => false,
        }
    }
}

struct Place {
    parent: DomRoot<Node>,
    before: Option<DomRoot<Node>>,
    spot: Spot,
    /// The replaced element whose child goes here.
    replaced: Option<Handle>,
}

impl Item {
    fn new(name: QualName, state: State) -> Handle {
        Rc::new(Item {
            name,
            is_integration_point: false,
            state: DomRefCell::new(state),
        })
    }

    fn of_other_node(state: State) -> Handle {
        Self::new(QualName::new(None, ns!(), local_name!("")), state)
    }

    pub(crate) fn of_element(element: &Element) -> Handle {
        let encoding = element.get_attribute_string_value(&local_name!("encoding"));
        Rc::new(Item {
            name: QualName::new(
                None,
                element.namespace().clone(),
                element.local_name().clone(),
            ),
            is_integration_point: encoding.is_some_and(|encoding| is_html(&encoding)),
            state: DomRefCell::new(State::Made(Dom::from_ref(element.upcast()))),
        })
    }

    pub(crate) fn node(&self) -> Option<DomRoot<Node>> {
        match &*self.state.borrow() {
            State::Made(node) => Some(node.as_rooted()),
            _ => None,
        }
    }

    fn set_state(&self, state: State) {
        *self.state.borrow_mut() = state;
    }

    fn take_new(&self) -> Option<New> {
        let mut state = self.state.borrow_mut();
        if !matches!(*state, State::New(_)) {
            return None;
        }
        match mem::replace(&mut *state, State::Removed(Spot::Nowhere)) {
            State::New(new) => Some(*new),
            _ => None,
        }
    }
}

fn is_html(encoding: &str) -> bool {
    encoding.eq_ignore_ascii_case("text/html") ||
        encoding.eq_ignore_ascii_case("application/xhtml+xml")
}

/// For the methods of [`TreeSink`], which don't get one.
macro_rules! context {
    ($cx:ident) => {
        // TODO: https://github.com/servo/servo/issues/42839
        let mut cx = unsafe { temp_cx() };
        let $cx = &mut cx;
    };
}

#[derive(JSTraceable)]
pub(crate) struct StreamSink {
    parser: MutNullableDom<HTMLStreamParser>,
    target: Dom<Node>,
    /// The new nodes go before this child of the target.
    reference: MutNullableDom<Node>,
    sanitizer: Option<Dom<Sanitizer>>,
    runs_scripts: bool,
    allows_shadow_roots: bool,
    /// For children of the target, if that is a fragment, see [`RegistryState::to_parts`].
    registry: MutNullableDom<CustomElementRegistry>,
    null_registry: Cell<NullRegistry>,
    /// The target, if this makes a whole document.
    document: Option<Dom<Document>>,
    document_item: Handle,
    line: Cell<u64>,
    /// From here on nothing changes in the page.
    is_stopped: Cell<bool>,
    /// Whether that is because the reference child was gone.
    has_lost_reference: Cell<bool>,
    /// The text that was read last, which goes into the page all at once.
    text_location: DomRefCell<Option<Location>>,
    text: DomRefCell<String>,
    /// All items since the parser was called last. It has them on the stack, where the garbage
    /// collector does not see them.
    recent: DomRefCell<Vec<Handle>>,
    /// The parser wants to take this out of its parent, mostly to put it into another one.
    to_remove: DomRefCell<Option<Handle>>,
    /// A form control that is not inserted yet, and its form.
    to_associate: DomRefCell<Option<(Handle, Handle)>>,
    /// At the end, elements are popped while the parser still holds its stack.
    pops_later: Cell<bool>,
    popped: DomRefCell<Vec<Handle>>,
    open_script: MutNullableDom<HTMLScriptElement>,
    /// See `Sink` in `servoparser/mod.rs` for these two.
    open_svg_style: MutNullableDom<SVGStyleElement>,
    open_svg_script: MutNullableDom<SVGScriptElement>,
    finished_svg_scripts: DomRefCell<Vec<Dom<SVGScriptElement>>>,
    reactions: Rc<CustomElementReactionStack>,
    markers: Markers,
}

impl StreamSink {
    pub(crate) fn new(
        target: &Node,
        reference: Option<&Node>,
        sanitizer: Option<&Sanitizer>,
        runs_scripts: bool,
        reactions: Rc<CustomElementReactionStack>,
    ) -> Self {
        Self {
            parser: Default::default(),
            target: Dom::from_ref(target),
            reference: MutNullableDom::new(reference),
            sanitizer: sanitizer.map(Dom::from_ref),
            runs_scripts,
            allows_shadow_roots: true,
            registry: Default::default(),
            null_registry: Cell::new(NullRegistry::No),
            document: None,
            document_item: Item::of_other_node(State::Document),
            line: Cell::new(1),
            is_stopped: Cell::new(false),
            has_lost_reference: Cell::new(false),
            text_location: Default::default(),
            text: Default::default(),
            recent: Default::default(),
            to_remove: Default::default(),
            to_associate: Default::default(),
            pops_later: Cell::new(false),
            popped: Default::default(),
            open_script: Default::default(),
            open_svg_style: Default::default(),
            open_svg_script: Default::default(),
            finished_svg_scripts: Default::default(),
            reactions,
            markers: Default::default(),
        }
    }

    pub(crate) fn for_document(mut self, document: &Document) -> Self {
        self.document = Some(Dom::from_ref(document));
        self
    }

    /// For a target that is a fragment.
    pub(crate) fn with_registry(self, registry: &RegistryState) -> Self {
        let (registry, null) = registry.to_parts();
        self.registry.set(registry);
        self.null_registry.set(null);
        self
    }

    pub(crate) fn allowing_shadow_roots(mut self, allows_shadow_roots: bool) -> Self {
        self.allows_shadow_roots = allows_shadow_roots;
        self
    }

    pub(crate) fn set_parser(&self, parser: &HTMLStreamParser) {
        self.parser.set(Some(parser));
    }

    pub(crate) fn stop(&self) {
        self.is_stopped.set(true);
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.is_stopped.get()
    }

    pub(crate) fn has_lost_reference(&self) -> bool {
        self.has_lost_reference.get()
    }

    /// The parser is done with what it got.
    pub(crate) fn settle(&self, cx: &mut JSContext) {
        self.flush_text(cx);
        self.remove_now(cx);
        self.to_associate.take();
        self.recent.take();
    }

    /// The elements that end from now on are popped by [`Self::pop_all`].
    pub(crate) fn pop_later(&self) {
        self.pops_later.set(true);
    }

    pub(crate) fn pop_all(&self, cx: &mut JSContext) {
        self.pops_later.set(false);
        let count = self.popped.borrow().len();
        for index in 0..count {
            let item = self.popped.borrow()[index].clone();
            self.pop_item(cx, &item);
        }
        self.popped.take();
        self.close_svg(cx);
    }

    pub(crate) fn take_open_script(&self) -> Option<DomRoot<HTMLScriptElement>> {
        self.open_script.take()
    }

    pub(crate) fn take_finished_svg_scripts(&self) -> Vec<DomRoot<SVGScriptElement>> {
        let scripts = self.finished_svg_scripts.take();
        scripts.iter().map(|script| script.as_rooted()).collect()
    }

    /// Returns `false`, and lets nothing in any more, if the page took the reference child away.
    pub(crate) fn has_root_place(&self) -> bool {
        let Some(reference) = self.reference.get() else {
            return true;
        };
        if reference.GetParentNode().as_deref() == Some(&*self.target) {
            return true;
        }
        self.has_lost_reference.set(true);
        self.stop();
        false
    }

    fn place_at(&self, spot: Spot, replaced: Option<Handle>) -> Option<Place> {
        let (parent, before) = match &spot {
            Spot::Nowhere => return None,
            Spot::Root if !self.has_root_place() => return None,
            Spot::Root => (self.target.as_rooted(), self.reference.get()),
            Spot::EndOf(parent) => (parent.as_rooted(), None),
            Spot::Before { sibling, parent } => {
                if sibling.GetParentNode().as_deref() != Some(&**parent) {
                    return None;
                }
                (parent.as_rooted(), Some(sibling.as_rooted()))
            },
            Spot::In(patch) => patch.place(),
        };
        Some(Place {
            parent,
            before,
            spot,
            replaced,
        })
    }

    fn place_before(&self, sibling: &Node, replaced: Option<Handle>) -> Option<Place> {
        let parent = sibling.GetParentNode()?;
        let spot = Spot::Before {
            sibling: Dom::from_ref(sibling),
            parent: Dom::from_ref(&parent),
        };
        self.place_at(spot, replaced)
    }

    fn place_in(&self, cx: &mut JSContext, item: &Handle) -> Option<Place> {
        let template = match &*item.state.borrow() {
            State::Document if let Some(document) = &self.document => {
                return self.place_at(Spot::EndOf(Dom::from_ref(document.upcast())), None);
            },
            State::Document | State::New(_) | State::Removed(_) | State::Patch(_) => return None,
            State::Root => return self.place_at(Spot::Root, None),
            State::Made(node) => return self.place_at(Spot::EndOf(node.clone()), None),
            State::Replaced(spot, _) => {
                return self.place_at(spot.clone(), Some(item.clone()));
            },
            State::ContentOf(template) => match &*template.state.borrow() {
                State::Patch(patch) => return self.place_at(Spot::In(patch.clone()), None),
                State::Made(template) => template.as_rooted(),
                _ => return None,
            },
        };
        let content = template.downcast::<HTMLTemplateElement>()?.Content(cx);
        self.place_at(Spot::EndOf(Dom::from_ref(content.upcast())), None)
    }

    fn place(&self, cx: &mut JSContext, location: &Location) -> Option<Place> {
        let (table, otherwise) = match location {
            Location::EndOf(item) => return self.place_in(cx, item),
            Location::BeforeTable(table, otherwise) => (table, otherwise),
        };
        let spot = match &*table.state.borrow() {
            State::Made(node) if node.GetParentNode().is_some() => {
                return self.place_before(node, None);
            },
            State::Removed(spot) => Some(spot.clone()),
            State::Replaced(spot, nodes) => {
                if let Some(first) = nodes.iter().find(|node| node.GetParentNode().is_some()) {
                    return self.place_before(first, None);
                }
                Some(spot.clone())
            },
            _ => None,
        };
        match spot {
            Some(spot) => self.place_at(spot, None),
            None => self.place_in(cx, otherwise),
        }
    }

    /// Custom elements react at once in a stream. Markup that is there as a whole is parsed and
    /// inserted in one step, in which no script may run, so there they wait for the method that
    /// was called to end.
    fn begin_reactions(&self) {
        if self.parser.get().is_some() {
            self.reactions.push_new_element_queue();
        }
    }

    fn end_reactions(&self, cx: &mut JSContext) {
        if self.parser.get().is_some() {
            self.reactions.pop_current_element_queue(cx);
        }
    }

    fn insert_node(&self, cx: &mut JSContext, node: &Node, place: &Place) {
        self.begin_reactions();
        // It fails if the page has put things where this would have no place.
        let is_in = Node::pre_insert(cx, node, &place.parent, place.before.as_deref()).is_ok();
        self.end_reactions(cx);
        if is_in &&
            let Some(replaced) = &place.replaced &&
            let State::Replaced(_, nodes) = &mut *replaced.state.borrow_mut()
        {
            nodes.push(Dom::from_ref(node));
        }
    }

    fn flush_text(&self, cx: &mut JSContext) {
        let Some(location) = self.text_location.take() else {
            return;
        };
        let text = self.text.take();
        if self.is_stopped() {
            return;
        }
        let Some(place) = self.place(cx, &location) else {
            return;
        };
        let previous = match &place.before {
            Some(before) => before.GetPreviousSibling(),
            None => place.parent.GetLastChild(),
        };
        if let Some(previous) = previous.and_then(DomRoot::downcast::<Text>) {
            previous.upcast::<CharacterData>().append_data(cx, &text);
            return;
        }
        let text = Text::new(cx, text.into(), &place.parent.owner_doc());
        self.insert_node(cx, text.upcast(), &place);
    }

    fn add_text(&self, cx: &mut JSContext, location: Location, text: StrTendril) {
        // Text that is not for them.
        let is_elsewhere = |node: &Node| match &location {
            Location::EndOf(item) => item.node().is_none_or(|parent| *parent != *node),
            Location::BeforeTable(..) => true,
        };
        if self
            .open_svg_style
            .get()
            .is_some_and(|style| is_elsewhere(style.upcast())) ||
            self.open_svg_script
                .get()
                .is_some_and(|script| is_elsewhere(script.upcast()))
        {
            self.close_svg(cx);
        }

        let goes_on = self
            .text_location
            .borrow()
            .as_ref()
            .is_some_and(|last| last.is(&location));
        if !goes_on {
            self.flush_text(cx);
            self.remove_now(cx);
            *self.text_location.borrow_mut() = Some(location);
        }
        self.text.borrow_mut().push_str(&text);
    }

    fn remove_now(&self, cx: &mut JSContext) {
        let Some(item) = self.to_remove.take() else {
            return;
        };
        if self.is_stopped() {
            return;
        }
        rooted_vec!(let mut nodes);
        match &*item.state.borrow() {
            State::Made(node) => nodes.push(node.clone()),
            State::Replaced(_, replaced) => nodes.extend(replaced.iter().cloned()),
            _ => {},
        }
        self.remove_nodes(cx, &nodes);
    }

    fn remove_nodes(&self, cx: &mut JSContext, nodes: &[Dom<Node>]) {
        self.begin_reactions();
        for node in nodes {
            node.remove_self(cx);
        }
        self.end_reactions(cx);
    }

    fn insert(&self, cx: &mut JSContext, location: Location, child: NodeOrText<Handle>) {
        match child {
            NodeOrText::AppendText(text) => self.add_text(cx, location, text),
            NodeOrText::AppendNode(item) => self.insert_item(cx, location, &item),
        }
    }

    fn insert_item(&self, cx: &mut JSContext, location: Location, item: &Handle) {
        self.flush_text(cx);
        let moves = self
            .to_remove
            .borrow()
            .as_ref()
            .is_some_and(|to_remove| Rc::ptr_eq(to_remove, item));
        if moves {
            self.to_remove.take();
        } else {
            self.remove_now(cx);
        }
        if self.is_stopped() {
            return;
        }

        if self.document.is_none() &&
            let Location::EndOf(parent) = &location &&
            matches!(*parent.state.borrow(), State::Document)
        {
            if item.name.local == local_name!("html") {
                item.set_state(State::Root);
            }
            return;
        }

        let Some(place) = self.place(cx, &location) else {
            // Its new parent was removed.
            if !self.is_stopped() {
                *self.to_remove.borrow_mut() = Some(item.clone());
                self.remove_now(cx);
                item.set_state(State::Removed(Spot::Nowhere));
            }
            return;
        };

        if let Some(new) = item.take_new() {
            self.begin_reactions();
            let node = self.make(cx, item, new, &place.parent);
            match node {
                Ok(node) => {
                    item.set_state(State::Made(Dom::from_ref(&node)));
                    self.insert_node(cx, &node, &place);
                },
                Err(Verdict::ReplaceWithChildren) => {
                    item.set_state(State::Replaced(place.spot, vec![]))
                },
                Err(_) => item.set_state(State::Removed(place.spot)),
            }
            self.end_reactions(cx);
            self.associate(cx, item);
            return;
        }

        rooted_vec!(let mut nodes);
        match &mut *item.state.borrow_mut() {
            State::Made(node) => nodes.push(node.clone()),
            State::Replaced(spot, replaced) => {
                *spot = place.spot.clone();
                nodes.extend(replaced.iter().cloned());
            },
            _ => {},
        }
        for node in nodes.iter() {
            if self.is_stopped() {
                return;
            }
            self.insert_node(cx, node, &place);
        }
    }

    /// Makes the node, unless the sanitizer is against it.
    fn make(
        &self,
        cx: &mut JSContext,
        item: &Item,
        new: New,
        parent: &Node,
    ) -> Result<DomRoot<Node>, Verdict> {
        let sanitizer = self.sanitizer.as_deref();
        let document = parent.owner_document();
        let (mut attributes, had_duplicate_attributes, line) = match new {
            New::Comment(text) => {
                if sanitizer.is_some_and(|sanitizer| !sanitizer.allows_comments()) {
                    return Err(Verdict::Remove);
                }
                let comment = Comment::new(cx, text.into(), &document, None);
                return Ok(DomRoot::upcast(comment));
            },
            New::Instruction { target, data } => {
                let target = DOMString::from(target);
                if sanitizer.is_some_and(|sanitizer| {
                    !sanitizer.allows_processing_instruction(target.clone())
                }) {
                    return Err(Verdict::Remove);
                }
                let instruction = ProcessingInstruction::new(cx, target, data.into(), &document);
                return Ok(DomRoot::upcast(instruction));
            },
            New::Element {
                attributes,
                had_duplicate_attributes,
                line,
            } => (attributes, had_duplicate_attributes, line),
        };

        let name = item.name.clone();
        if let Some(sanitizer) = sanitizer {
            match sanitizer.verdict_on(&name.local, &name.ns) {
                Verdict::Keep => {
                    sanitizer.filter_attributes(&name.local, &name.ns, &mut attributes)
                },
                verdict => return Err(verdict),
            }
        }

        let is = attributes
            .iter()
            .find(|attribute| attribute.name.ns == ns!() && &*attribute.name.local == "is")
            .map(|attribute| html5ever::LocalName::from(&*attribute.value));
        let creator = ElementCreator::ParserCreated(line);
        let mode = CustomElementCreationMode::Asynchronous;
        let registry = if *parent == *self.target &&
            parent.is::<DocumentFragment>() &&
            !parent.is::<ShadowRoot>()
        {
            RegistryState::from_parts(self.registry.get().as_deref(), self.null_registry.get())
        } else {
            RegistryState::of(parent)
        };
        let element =
            create_element_for(cx, name, is, &document, creator, mode, None, Some(registry));

        // These come first, as attributes can make them run.
        if let Some(script) = element.downcast::<HTMLScriptElement>() {
            match self.parser.get() {
                Some(parser) if self.runs_scripts => script.set_stream(&parser),
                _ => script.set_already_started(true),
            }
            self.open_script.set(Some(script));
        } else if let Some(script) = element.downcast::<SVGScriptElement>() {
            if self.runs_scripts {
                self.open_svg_script.set(Some(script));
            } else {
                script.forget(cx);
            }
        } else if let Some(style) = element.downcast::<SVGStyleElement>() {
            style.style_block().set_open();
            self.open_svg_style.set(Some(style));
        }

        for attribute in attributes {
            element.set_attribute_from_parser(
                cx,
                attribute.name,
                String::from(attribute.value).into(),
            );
        }
        if had_duplicate_attributes {
            element.set_had_duplicate_attributes(cx.no_gc());
        }
        if let Some(html_element) = element.downcast::<HTMLElement>() &&
            element.is_resettable() &&
            !html_element.is_form_associated_custom_element()
        {
            element.reset(cx);
        }
        Ok(DomRoot::upcast(element))
    }

    /// Step 15 of <https://html.spec.whatwg.org/multipage/#create-an-element-for-the-token>,
    /// once the control is where it belongs.
    fn associate(&self, cx: &mut JSContext, item: &Handle) {
        let Some((control, form)) = self.to_associate.take() else {
            return;
        };
        if !Rc::ptr_eq(&control, item) || self.is_stopped() {
            return;
        }
        let (Some(control), Some(form)) = (control.node(), form.node()) else {
            return;
        };
        let root_of = |node: &Node| node.inclusive_ancestors(ShadowIncluding::No).last();
        if root_of(&control) != root_of(&form) {
            return;
        }
        let Some(form) = form.downcast::<HTMLFormElement>() else {
            return;
        };
        if let Some(control) = control
            .downcast::<Element>()
            .and_then(|element| element.as_maybe_form_control())
        {
            control.set_form_owner_from_parser(cx, form);
        }
    }

    /// The SVG elements whose end the parser does not tell.
    fn close_svg(&self, cx: &mut JSContext) {
        if self.open_svg_style.get().is_none() && self.open_svg_script.get().is_none() {
            return;
        }
        self.flush_text(cx);
        if let Some(style) = self.open_svg_style.take() {
            style.style_block().popped(cx, style.upcast());
        }
        if let Some(script) = self.open_svg_script.take() {
            self.finished_svg_scripts
                .borrow_mut()
                .push(Dom::from_ref(&*script));
        }
    }

    fn pop_item(&self, cx: &mut JSContext, item: &Handle) {
        self.close_svg(cx);
        let patch = match &*item.state.borrow() {
            State::Patch(patch) if !self.is_stopped() => Some(patch.clone()),
            _ => None,
        };
        if let Some(patch) = patch {
            self.begin_reactions();
            patch.finish(cx);
            self.end_reactions(cx);
        }
        let Some(node) = item.node() else {
            return;
        };
        if self
            .open_script
            .get()
            .is_some_and(|script| *script.upcast::<Node>() == *node)
        {
            self.open_script.set(None);
        }
        self.begin_reactions();
        vtable_for(&node).pop(cx);
        self.end_reactions(cx);
    }

    fn start_patch(
        &self,
        cx: &mut JSContext,
        parent: &Handle,
        template: &Handle,
        mut attributes: Vec<Attribute>,
    ) -> bool {
        if let Some(sanitizer) = &self.sanitizer {
            let name = &template.name;
            if sanitizer.verdict_on(&name.local, &name.ns) != Verdict::Keep {
                return false;
            }
            sanitizer.filter_attributes(&name.local, &name.ns, &mut attributes);
        }
        let Some(name) = attributes
            .iter()
            .find(|attribute| attribute.name.local == local_name!("for"))
        else {
            return false;
        };
        let Some(place) = self.place_in(cx, parent) else {
            return false;
        };
        // Also for a patch in a patch: nothing outside of the target may be found.
        let is_root = matches!(place.spot, Spot::Root) || *place.parent == *self.target;
        let Some(patch) = self
            .markers
            .find_patch(cx, &place.parent, is_root, &name.value)
        else {
            return false;
        };
        // As for the safe methods: nothing sanitized becomes the text of a script.
        if self.sanitizer.is_some() &&
            patch.place().0.downcast::<Element>().is_some_and(is_script)
        {
            return false;
        }
        template.set_state(State::Patch(patch.clone()));
        self.begin_reactions();
        patch.clear(cx);
        self.end_reactions(cx);
        true
    }

    fn add(&self, item: Handle) -> Handle {
        self.recent.borrow_mut().push(item.clone());
        item
    }
}

#[expect(unsafe_code)]
impl TreeSink for StreamSink {
    type Output = Self;

    fn finish(self) -> Self {
        self
    }

    type Handle = Handle;
    type ElemName<'a>
        = ExpandedName<'a>
    where
        Self: 'a;

    fn parse_error(&self, _message: Cow<'static, str>) {}

    fn get_document(&self) -> Handle {
        self.document_item.clone()
    }

    fn elem_name<'a>(&self, target: &'a Handle) -> ExpandedName<'a> {
        target.name.expanded()
    }

    fn create_element(
        &self,
        name: QualName,
        attributes: Vec<Attribute>,
        flags: ElementFlags,
    ) -> Handle {
        context!(cx);
        self.close_svg(cx);
        let is_integration_point = attributes.iter().any(|attribute| {
            attribute.name.local == local_name!("encoding") && is_html(&attribute.value)
        });
        self.add(Rc::new(Item {
            name,
            is_integration_point,
            state: DomRefCell::new(State::New(Box::new(New::Element {
                attributes,
                had_duplicate_attributes: flags.had_duplicate_attributes,
                line: self.line.get(),
            }))),
        }))
    }

    fn create_comment(&self, text: StrTendril) -> Handle {
        context!(cx);
        self.close_svg(cx);
        let new = New::Comment(text.into());
        self.add(Item::of_other_node(State::New(Box::new(new))))
    }

    fn create_pi(&self, target: StrTendril, data: StrTendril) -> Handle {
        context!(cx);
        self.close_svg(cx);
        let new = New::Instruction {
            target: target.into(),
            data: data.into(),
        };
        self.add(Item::of_other_node(State::New(Box::new(new))))
    }

    fn append(&self, parent: &Handle, child: NodeOrText<Handle>) {
        context!(cx);
        self.insert(cx, Location::EndOf(parent.clone()), child);
    }

    fn append_based_on_parent_node(
        &self,
        table: &Handle,
        otherwise: &Handle,
        child: NodeOrText<Handle>,
    ) {
        context!(cx);
        let location = Location::BeforeTable(table.clone(), otherwise.clone());
        self.insert(cx, location, child);
    }

    fn append_before_sibling(&self, sibling: &Handle, child: NodeOrText<Handle>) {
        context!(cx);
        let location = Location::BeforeTable(sibling.clone(), self.document_item.clone());
        self.insert(cx, location, child);
    }

    fn append_doctype_to_document(
        &self,
        name: StrTendril,
        public_id: StrTendril,
        system_id: StrTendril,
    ) {
        let Some(document) = &self.document else {
            return;
        };
        context!(cx);
        let doctype = DocumentType::new(
            cx,
            String::from(name).into(),
            Some(String::from(public_id).into()),
            Some(String::from(system_id).into()),
            document,
        );
        let _ = document.upcast::<Node>().AppendChild(cx, doctype.upcast());
    }

    fn mark_script_already_started(&self, item: &Handle) {
        // New ones are marked in `make`, if they may not run. This is for one without an end.
        if let Some(node) = item.node() &&
            let Some(script) = node.downcast::<HTMLScriptElement>()
        {
            script.set_unfinished();
        }
    }

    fn pop(&self, item: &Handle) {
        // The parser has it only on the stack now, and what follows can run scripts.
        self.recent.borrow_mut().push(item.clone());
        if self.pops_later.get() {
            self.popped.borrow_mut().push(item.clone());
            return;
        }
        context!(cx);
        self.flush_text(cx);
        self.pop_item(cx, item);
    }

    fn get_template_contents(&self, target: &Handle) -> Handle {
        // The same text can come in pieces.
        if let Some(Location::EndOf(last)) = &*self.text_location.borrow() &&
            let State::ContentOf(template) = &*last.state.borrow() &&
            Rc::ptr_eq(template, target)
        {
            return last.clone();
        }
        self.add(Item::of_other_node(State::ContentOf(target.clone())))
    }

    fn same_node(&self, x: &Handle, y: &Handle) -> bool {
        Rc::ptr_eq(x, y)
    }

    fn set_quirks_mode(&self, mode: QuirksMode) {
        if let Some(document) = &self.document {
            document.set_quirks_mode(match mode {
                QuirksMode::Quirks => StyleQuirksMode::Quirks,
                QuirksMode::LimitedQuirks => StyleQuirksMode::LimitedQuirks,
                QuirksMode::NoQuirks => StyleQuirksMode::NoQuirks,
            });
        }
    }

    fn add_attrs_if_missing(&self, target: &Handle, mut attributes: Vec<Attribute>) {
        context!(cx);
        self.flush_text(cx);
        if self.is_stopped() {
            return;
        }
        let Some(node) = target.node() else {
            return;
        };
        let Some(element) = node.downcast::<Element>() else {
            return;
        };
        if let Some(sanitizer) = &self.sanitizer {
            sanitizer.filter_attributes(&target.name.local, &target.name.ns, &mut attributes);
        }
        self.begin_reactions();
        for attribute in attributes {
            element.set_attribute_from_parser(
                cx,
                attribute.name,
                String::from(attribute.value).into(),
            );
        }
        self.end_reactions(cx);
    }

    fn associate_with_form(
        &self,
        target: &Handle,
        form: &Handle,
        _nodes: (&Handle, Option<&Handle>),
    ) {
        *self.to_associate.borrow_mut() = Some((target.clone(), form.clone()));
    }

    /// It stays until the parser says where it goes, as nothing may be lost if the page stops this
    /// in between.
    fn remove_from_parent(&self, target: &Handle) {
        context!(cx);
        self.flush_text(cx);
        self.remove_now(cx);
        *self.to_remove.borrow_mut() = Some(target.clone());
    }

    fn reparent_children(&self, from: &Handle, to: &Handle) {
        context!(cx);
        self.flush_text(cx);
        self.remove_now(cx);
        if self.is_stopped() {
            return;
        }
        let Some(from) = from.node() else {
            return;
        };

        // It is new, and the next thing that happens is that it goes into `from`.
        if let Some(new) = to.take_new() {
            self.begin_reactions();
            match self.make(cx, to, new, &from) {
                Ok(node) => to.set_state(State::Made(Dom::from_ref(&node))),
                Err(Verdict::ReplaceWithChildren) => to.set_state(State::Replaced(
                    Spot::EndOf(Dom::from_ref(&from)),
                    from.children()
                        .map(|child| Dom::from_ref(&*child))
                        .collect(),
                )),
                Err(_) => {},
            }
            self.end_reactions(cx);
        }

        if let Some(to) = to.node() {
            self.begin_reactions();
            while !self.is_stopped() &&
                let Some(child) = from.GetFirstChild()
            {
                // The page can have put one into the other.
                if Node::pre_insert(cx, &child, &to, None).is_err() {
                    break;
                }
            }
            self.end_reactions(cx);
        } else if matches!(*to.state.borrow(), State::Removed(_)) {
            rooted_vec!(let children <- from.children().map(|child| Dom::from_ref(&*child)));
            self.remove_nodes(cx, &children);
        }
    }

    fn is_mathml_annotation_xml_integration_point(&self, item: &Handle) -> bool {
        item.is_integration_point
    }

    fn set_current_line(&self, line: u64) {
        self.line.set(line);
    }

    fn allow_declarative_shadow_roots(&self, _intended_parent: &Handle) -> bool {
        self.allows_shadow_roots
    }

    fn attach_declarative_shadow(
        &self,
        host: &Handle,
        template: &Handle,
        attributes: &[Attribute],
    ) -> bool {
        context!(cx);
        self.flush_text(cx);
        self.remove_now(cx);
        if self.is_stopped() {
            return false;
        }
        if !attributes
            .iter()
            .any(|attribute| attribute.name.local == local_name!("shadowrootmode"))
        {
            return self.start_patch(cx, host, template, attributes.to_vec());
        }
        let Some(host) = host.node() else {
            return false;
        };
        if host
            .downcast::<Element>()
            .is_none_or(|host| host.shadow_root().is_some())
        {
            return false;
        }

        let mut attributes = attributes.to_vec();
        if let Some(sanitizer) = &self.sanitizer {
            let name = &template.name;
            if sanitizer.verdict_on(&name.local, &name.ns) != Verdict::Keep {
                return false;
            }
            sanitizer.filter_attributes(&name.local, &name.ns, &mut attributes);
            if !attributes
                .iter()
                .any(|attribute| attribute.name.local == local_name!("shadowrootmode"))
            {
                return false;
            }
        }

        let element = Element::create(
            cx,
            template.name.clone(),
            None,
            &host.owner_document(),
            ElementCreator::ParserCreated(self.line.get()),
            CustomElementCreationMode::Asynchronous,
            None,
        );
        if !attach_declarative_shadow_inner(cx, &host, element.upcast(), &attributes) {
            return false;
        }
        template.set_state(State::Made(Dom::from_ref(element.upcast())));
        true
    }

    fn maybe_clone_an_option_into_selectedcontent(&self, option: &Handle) {
        context!(cx);
        self.flush_text(cx);
        if self.is_stopped() {
            return;
        }
        if let Some(node) = option.node() &&
            let Some(option) = node.downcast::<HTMLOptionElement>()
        {
            self.begin_reactions();
            option.maybe_clone_an_option_into_selectedcontent(cx);
            self.end_reactions(cx);
        }
    }
}
