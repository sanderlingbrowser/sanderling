/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: `streamHTML()` and its relatives, which return a stream that takes markup.
//!
//! See <https://html.spec.whatwg.org/multipage/#html-streaming-methods>. The parser of documents
//! knows nothing of this. `html_stream_sink.rs` has what puts the nodes into the page.

#![cfg_attr(crown, expect(crown::unrooted_must_root))]

use std::cell::Cell;
use std::rc::Rc;

use dom_struct::dom_struct;
use html5ever::buffer_queue::BufferQueue;
use html5ever::tendril::StrTendril;
use html5ever::tokenizer::{TokenSink, Tokenizer, TokenizerOpts};
use html5ever::tree_builder::{QuirksMode, TreeBuilder, TreeBuilderOpts, TreeSink};
use js::context::JSContext;
use js::conversions::{ConversionResult, FromJSValConvertible};
use js::jsval::UndefinedValue;
use js::rust::HandleValue;
use markup5ever::TokenizerResult;
use script_bindings::cell::DomRefCell;
use script_bindings::conversions::StringificationBehavior;
use script_bindings::reflector::{Reflector, reflect_weak_referenceable_dom_object};
use script_bindings::trace::CustomTraceable;
use style::context::QuirksMode as StyleQuirksMode;

use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::error::{Error, ErrorResult, ErrorToJsval, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot, MutNullableDom};
use crate::dom::bindings::settings_stack::is_execution_stack_empty;
use crate::dom::bindings::str::DOMString;
use crate::dom::bindings::trace::RootedTraceableBox;
use crate::dom::document::{Document, PendingInOrderScriptVec};
use crate::dom::documentfragment::DocumentFragment;
use crate::dom::customelementregistry::RegistryState;
use crate::dom::element::Element;
use crate::dom::globalscope::GlobalScope;
use crate::dom::html::htmlformelement::HTMLFormElement;
use crate::dom::html::htmlscriptelement::{HTMLScriptElement, ScriptResult};
use crate::dom::html_insertion::{
    cannot_have_html, ensure_can_add_html, parent_for_html_insertion, target_of,
};
use crate::dom::iterators::ShadowIncluding;
use crate::dom::node::{Node, NodeTraits};
use crate::dom::promise::{Promise, RootedPromise, TracedPromise};
use crate::dom::sanitizer::{Sanitizer, is_script};
use crate::dom::security::html_stream_sink::{Handle, Item, StreamSink};
use crate::dom::stream::countqueuingstrategy::extract_size_algorithm;
use crate::dom::stream::writablestream::{WritableStream, create_writable_stream};
use crate::dom::stream::writablestreamdefaultcontroller::UnderlyingSinkTypeRef;
use crate::dom::trustedtypes::trustedhtmlparseroptions::ParserOptions;
use crate::dom::window::Window;
use crate::realms::enter_auto_realm;

/// Where the markup goes, as [`crate::dom::sanitizer::HTMLPlace`] for the other methods.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum StreamPlace {
    All,
    Start,
    End,
    Before,
    After,
    InsteadOf,
}

#[derive(Clone, Copy, JSTraceable, MallocSizeOf, PartialEq)]
enum State {
    /// Takes markup.
    Open,
    /// The stream was closed, but not all markup is parsed yet.
    Closing,
    Finished,
    Aborted,
}

#[dom_struct]
pub(crate) struct HTMLStreamParser {
    reflector_: Reflector,
    /// The document of the element in whose context this parses.
    document: Dom<Document>,
    stream: MutNullableDom<WritableStream>,
    #[ignore_malloc_size_of = "Defined in html5ever"]
    tokenizer: StreamTokenizer,
    #[ignore_malloc_size_of = "Defined in html5ever"]
    #[no_trace]
    input: BufferQueue,
    /// What was written while the parser was running.
    #[ignore_malloc_size_of = "Defined in html5ever"]
    #[no_trace]
    further_input: DomRefCell<Vec<StrTendril>>,
    state: Cell<State>,
    is_running: Cell<bool>,
    /// Whether the document went away.
    is_destroyed: Cell<bool>,
    close_promise: DomRefCell<Option<TracedPromise>>,
    /// The parser waits for this one.
    blocking_script: MutNullableDom<HTMLScriptElement>,
    deferred_scripts: PendingInOrderScriptVec,
    runs_deferred_script: Cell<bool>,
}

/// `place` has to be one in the element itself.
pub(crate) fn stream_html_into_element(
    cx: &mut JSContext,
    element: &Element,
    options: &ParserOptions,
    safe: bool,
    place: StreamPlace,
) -> Fallible<DomRoot<WritableStream>> {
    if place != StreamPlace::All {
        ensure_can_add_html(element)?;
    }
    let target = target_of(cx, element);
    HTMLStreamParser::start(cx, &target, element, element.upcast(), options, safe, place)
}

/// `place` has to be relative to `node`.
pub(crate) fn stream_html_beside(
    cx: &mut JSContext,
    node: &Node,
    options: &ParserOptions,
    safe: bool,
    place: StreamPlace,
) -> Fallible<DomRoot<WritableStream>> {
    let Some((parent, context)) = parent_for_html_insertion(node)? else {
        return Err(cannot_have_html("The node has no parent"));
    };
    HTMLStreamParser::start(cx, &parent, &context, node, options, safe, place)
}

impl HTMLStreamParser {
    /// `node` is the one whose method was called.
    pub(crate) fn start(
        cx: &mut JSContext,
        target: &Node,
        context: &Element,
        node: &Node,
        options: &ParserOptions,
        safe: bool,
        place: StreamPlace,
    ) -> Fallible<DomRoot<WritableStream>> {
        if is_script(context) {
            return Err(Error::NotSupported(Some(
                "Cannot stream into a script".into(),
            )));
        }
        let document = context.owner_document();
        if document.is_destroyed() {
            return Err(Error::InvalidState(Some(
                "The document is no longer there".into(),
            )));
        }
        let window = context.owner_window();
        let sanitizer = Sanitizer::for_parser(cx, &window, options, safe)?;

        let reference = match place {
            StreamPlace::All | StreamPlace::End => None,
            StreamPlace::Start => target.GetFirstChild(),
            StreamPlace::Before => Some(DomRoot::from_ref(node)),
            StreamPlace::After | StreamPlace::InsteadOf => node.GetNextSibling(),
        };
        let global = node.owner_global();
        let sink = StreamSink::new(
            target,
            reference.as_deref(),
            sanitizer.as_deref(),
            options.run_scripts && !safe,
            document.custom_element_reaction_stack(),
        );
        let parser = Self::new(cx, &global, &document, context, sink);

        let size_algorithm = extract_size_algorithm(cx, &Default::default());
        let stream = create_writable_stream(
            cx,
            &global,
            1.0,
            size_algorithm,
            UnderlyingSinkTypeRef::HTML(&parser),
        )?;
        parser.stream.set(Some(&stream));
        document.add_html_stream(&parser);

        match place {
            StreamPlace::All => Node::replace_all(cx, None, target),
            StreamPlace::InsteadOf => node.remove_self(cx),
            _ => {},
        }
        Ok(stream)
    }

    fn new(
        cx: &mut JSContext,
        global: &GlobalScope,
        document: &Document,
        context: &Element,
        sink: StreamSink,
    ) -> DomRoot<Self> {
        let tokenizer = new_tokenizer(document, context, sink);
        let parser = reflect_weak_referenceable_dom_object(
            cx,
            Rc::new(Self {
                reflector_: Reflector::new(),
                document: Dom::from_ref(document),
                stream: Default::default(),
                tokenizer,
                input: Default::default(),
                further_input: Default::default(),
                state: Cell::new(State::Open),
                is_running: Cell::new(false),
                is_destroyed: Cell::new(false),
                close_promise: Default::default(),
                blocking_script: Default::default(),
                deferred_scripts: Default::default(),
                runs_deferred_script: Cell::new(false),
            }),
            global,
        );
        parser.sink().set_parser(&parser);
        parser
    }

    fn sink(&self) -> &StreamSink {
        &self.tokenizer.sink.sink
    }

    /// Why nothing more can be put into the page, if so.
    fn failure(&self) -> Option<Error> {
        if self.is_destroyed.get() {
            Some(Error::InvalidState(Some(
                "The document is no longer there".into(),
            )))
        } else if self.sink().has_lost_reference() {
            Some(cannot_have_html("The place of the markup is gone"))
        } else {
            None
        }
    }

    /// The write algorithm of the stream.
    pub(crate) fn write(
        &self,
        cx: &mut JSContext,
        global: &GlobalScope,
        chunk: HandleValue,
    ) -> RootedPromise {
        // This can run the script of an object.
        let text = match DOMString::from_jsval(cx, chunk, StringificationBehavior::Default) {
            Ok(ConversionResult::Success(text)) => text,
            _ => {
                let promise = Promise::new(cx, global);
                promise.reject_error(cx, Error::JSFailed);
                self.abort(cx);
                return promise;
            },
        };
        if self.state.get() == State::Open && self.sink().has_root_place() {
            let text = StrTendril::from(text.to_string());
            if self.is_running.get() {
                self.further_input.borrow_mut().push(text);
            } else {
                self.input.push_back(text);
                if self.blocking_script.get().is_none() {
                    self.run(cx);
                }
            }
        }
        match self.failure() {
            Some(error) => {
                self.abort(cx);
                let promise = Promise::new(cx, global);
                promise.reject_error(cx, error);
                promise
            },
            None => Promise::new_resolved(cx, global, ()),
        }
    }

    /// The close algorithm of the stream.
    pub(crate) fn close(&self, cx: &mut JSContext, global: &GlobalScope) -> RootedPromise {
        let promise = Promise::new(cx, global);
        if self.state.get() != State::Open {
            promise.resolve_native(cx, &());
            return promise;
        }
        self.state.set(State::Closing);
        *self.close_promise.borrow_mut() = Some(promise.to_traced());
        if !self.is_running.get() && self.blocking_script.get().is_none() {
            self.finish(cx);
        }
        promise
    }

    /// The abort algorithm of the stream.
    pub(crate) fn abort(&self, cx: &mut JSContext) {
        if matches!(self.state.get(), State::Finished | State::Aborted) {
            return;
        }
        self.state.set(State::Aborted);
        self.sink().stop();
        if let Some(script) = self.blocking_script.take() {
            script.unblock_rendering();
        }
        for script in self.deferred_scripts.take_all() {
            script.unblock_rendering();
        }
        self.document.remove_html_stream(self);
        if !self.is_running.get() {
            self.pop_after_abort(cx);
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#abort-a-parser>
    fn pop_after_abort(&self, cx: &mut JSContext) {
        let sink = self.sink();
        if let Some(script) = sink.take_open_script() {
            script.set_already_started(true);
        }
        while self.input.pop_front().is_some() {}
        self.further_input.take();
        sink.pop_later();
        self.tokenizer.sink.end();
        sink.pop_all(cx);
        for script in sink.take_finished_svg_scripts() {
            script.forget(cx);
        }
        sink.settle(cx);
    }

    /// The document goes away.
    pub(crate) fn destroy(&self, cx: &mut JSContext) {
        if matches!(self.state.get(), State::Finished | State::Aborted) {
            return;
        }
        let global = self.global();
        let mut realm = enter_auto_realm(cx, &*global);
        let cx = &mut realm.current_realm();
        self.is_destroyed.set(true);
        self.abort(cx);
        self.report_failure(cx);
    }

    /// Nobody waits for the result of what has just failed, other than who closed the stream.
    fn report_failure(&self, cx: &mut JSContext) {
        let Some(error) = self.failure() else {
            return;
        };
        if let Some(promise) = self.close_promise.take() {
            promise.root(cx).reject_error(cx, error);
            return;
        }
        let Some(stream) = self.stream.get() else {
            return;
        };
        let global = self.global();
        rooted!(&in(cx) let mut value = UndefinedValue());
        error.to_jsval(cx, &global, value.handle_mut());
        stream
            .get_default_controller()
            .error_if_needed(cx, value.handle(), &global);
    }

    /// Parses what there is, until a script blocks it.
    fn run(&self, cx: &mut JSContext) {
        let sink = self.sink();
        self.is_running.set(true);
        loop {
            let result = self.tokenizer.feed(&self.input);
            // The parser does not hold this script any more, and others can run before it.
            let _script = match &result {
                TokenizerResult::Script(script) => script.node(),
                _ => None,
            };
            sink.settle(cx);
            self.run_finished_svg_scripts(cx);
            if sink.is_stopped() {
                if let TokenizerResult::Script(script) = result {
                    sink.mark_script_already_started(&script);
                }
                break;
            }
            match result {
                TokenizerResult::Script(script) => {
                    self.run_script(cx, &script);
                    if sink.is_stopped() || self.blocking_script.get().is_some() {
                        break;
                    }
                },
                TokenizerResult::EncodingIndicator(_) => {},
                TokenizerResult::Done => {
                    let further_input = self.further_input.take();
                    if further_input.is_empty() {
                        break;
                    }
                    for text in further_input {
                        self.input.push_back(text);
                    }
                },
            }
        }
        self.is_running.set(false);
        if self.state.get() == State::Aborted {
            self.pop_after_abort(cx);
        }
    }

    fn run_script(&self, cx: &mut JSContext, script: &Handle) {
        let Some(node) = script.node() else {
            return;
        };
        let Some(script) = node.downcast::<HTMLScriptElement>() else {
            return;
        };
        if script.already_started() {
            return;
        }
        if is_execution_stack_empty() {
            self.document.window().perform_a_microtask_checkpoint(cx);
        }
        if self.sink().is_stopped() || !self.may_run(&node) {
            script.set_already_started(true);
            return;
        }
        script.set_initial_script_text();
        script.prepare(cx, None);
    }

    /// Not if the page has put it into another document. Without one it runs as soon as it gets
    /// there, as any other.
    fn may_run(&self, script: &Node) -> bool {
        !script.is_connected() || *script.owner_doc() == *self.document
    }

    fn run_finished_svg_scripts(&self, cx: &mut JSContext) {
        for script in self.sink().take_finished_svg_scripts() {
            if self.sink().is_stopped() || !self.may_run(script.upcast()) {
                script.forget(cx);
                continue;
            }
            if is_execution_stack_empty() {
                self.document.window().perform_a_microtask_checkpoint(cx);
            }
            script.run_after_parsing(cx);
        }
    }

    /// The stream was closed, and there is no more markup.
    fn finish(&self, cx: &mut JSContext) {
        let sink = self.sink();
        self.is_running.set(true);
        sink.pop_later();
        self.tokenizer.end();
        sink.settle(cx);
        sink.pop_all(cx);
        sink.settle(cx);
        self.run_finished_svg_scripts(cx);
        self.is_running.set(false);

        if self.failure().is_some() {
            self.abort(cx);
            self.report_failure(cx);
            return;
        }
        if self.state.get() == State::Closing {
            self.state.set(State::Finished);
            self.document.remove_html_stream(self);
            self.queue_deferred_script();
        }
        if let Some(promise) = self.close_promise.take() {
            promise.root(cx).resolve_native(cx, &());
        }
    }

    pub(crate) fn set_blocking_script(&self, script: &HTMLScriptElement) {
        if !self.sink().is_stopped() {
            self.blocking_script.set(Some(script));
        }
    }

    pub(crate) fn blocking_script_loaded(
        &self,
        cx: &mut JSContext,
        script: &HTMLScriptElement,
        result: ScriptResult,
    ) {
        // Otherwise the stream was aborted.
        if self.blocking_script.get().as_deref() != Some(script) {
            return;
        }
        let mut realm = enter_auto_realm(cx, &*self.document);
        let cx = &mut realm.current_realm();
        self.blocking_script.set(None);

        self.is_running.set(true);
        script.execute(cx, result);
        if is_execution_stack_empty() {
            self.document.window().perform_a_microtask_checkpoint(cx);
        }
        self.is_running.set(false);

        // `run` also looks whether the stream was aborted.
        for text in self.further_input.take() {
            self.input.push_back(text);
        }
        self.run(cx);
        if self.failure().is_some() {
            self.abort(cx);
            self.report_failure(cx);
        } else if self.state.get() == State::Closing && self.blocking_script.get().is_none() {
            self.finish(cx);
        }
    }

    pub(crate) fn add_deferred_script(&self, script: &HTMLScriptElement) {
        if !self.sink().is_stopped() {
            self.deferred_scripts.push(script);
        }
    }

    pub(crate) fn deferred_script_loaded(&self, script: &HTMLScriptElement, result: ScriptResult) {
        // They are all gone once the stream was aborted.
        self.deferred_scripts.loaded_if_there(script, result);
        if self.state.get() == State::Finished {
            self.queue_deferred_script();
        }
    }

    fn queue_deferred_script(&self) {
        if self.deferred_scripts.is_empty() || self.runs_deferred_script.replace(true) {
            return;
        }
        let parser = Trusted::new(self);
        self.document
            .owner_global()
            .task_manager()
            .dom_manipulation_task_source()
            .queue(task!(run_deferred_script_of_html_stream: move |cx| {
                let parser = parser.root();
                parser.runs_deferred_script.set(false);
                let next = parser.deferred_scripts.take_next_ready_to_be_executed();
                if let Some((script, result)) = next {
                    script.execute(cx, result);
                    parser.queue_deferred_script();
                }
            }));
    }
}

type StreamTokenizer = Tokenizer<TreeBuilder<Handle, StreamSink>>;

fn new_tokenizer(document: &Document, context: &Element, sink: StreamSink) -> StreamTokenizer {
    let scripting_enabled = document.scripting_enabled();
    let tree_builder_options = TreeBuilderOpts {
        scripting_enabled,
        quirks_mode: match document.quirks_mode() {
            StyleQuirksMode::Quirks => QuirksMode::Quirks,
            StyleQuirksMode::LimitedQuirks => QuirksMode::LimitedQuirks,
            StyleQuirksMode::NoQuirks => QuirksMode::NoQuirks,
        },
        ..Default::default()
    };
    let form = context
        .upcast::<Node>()
        .inclusive_ancestors(ShadowIncluding::No)
        .find(|ancestor| ancestor.is::<HTMLFormElement>())
        .and_then(DomRoot::downcast::<Element>);
    let tree_builder = TreeBuilder::new_for_fragment(
        sink,
        Item::of_element(context),
        form.map(|form| Item::of_element(&form)),
        tree_builder_options,
    );
    let tokenizer_options = TokenizerOpts {
        initial_state: Some(tree_builder.tokenizer_state_for_context_elem(scripting_enabled)),
        ..Default::default()
    };
    Tokenizer::new(tree_builder, tokenizer_options)
}

/// For markup that is there as a whole.
#[derive(JSTraceable)]
struct WholeParser {
    tokenizer: StreamTokenizer,
}

impl WholeParser {
    fn parse(cx: &mut JSContext, tokenizer: StreamTokenizer, html: DOMString) {
        let parser = RootedTraceableBox::new(Self { tokenizer });
        let sink = &parser.tokenizer.sink.sink;
        let input = BufferQueue::default();
        input.push_back(StrTendril::from(String::from(html)));
        // It stops for scripts, but they don't run here.
        while !matches!(parser.tokenizer.feed(&input), TokenizerResult::Done) {}
        sink.settle(cx);
        sink.pop_later();
        parser.tokenizer.end();
        sink.settle(cx);
        sink.pop_all(cx);
        sink.settle(cx);
    }
}

/// The result is in a document where nothing loads or runs.
pub(crate) fn parse_sanitized_fragment(
    cx: &mut JSContext,
    context: &Element,
    html: DOMString,
    sanitizer: &Sanitizer,
    allows_shadow_roots: bool,
    registry: &RegistryState,
) -> DomRoot<Node> {
    let document = context.owner_document();
    let inert_document = document.appropriate_template_contents_owner_document(cx);
    let fragment = DomRoot::upcast::<Node>(DocumentFragment::new(cx, &inert_document));
    let sink = StreamSink::new(
        &fragment,
        None,
        Some(sanitizer),
        false,
        document.custom_element_reaction_stack(),
    )
    .allowing_shadow_roots(allows_shadow_roots)
    .with_registry(registry);
    WholeParser::parse(cx, new_tokenizer(&document, context, sink), html);
    fragment
}

/// `document` has to be new, and without a browsing context.
pub(crate) fn parse_sanitized_document(
    cx: &mut JSContext,
    window: &Window,
    document: &Document,
    html: DOMString,
    options: &ParserOptions,
    safe: bool,
) -> ErrorResult {
    let sanitizer = Sanitizer::for_parser(cx, window, options, safe)?;
    let sink = StreamSink::new(
        document.upcast(),
        None,
        sanitizer.as_deref(),
        false,
        document.custom_element_reaction_stack(),
    )
    .for_document(document);
    let tree_builder_options = TreeBuilderOpts {
        scripting_enabled: false,
        ..Default::default()
    };
    let tree_builder = TreeBuilder::new(sink, tree_builder_options);
    WholeParser::parse(cx, Tokenizer::new(tree_builder, Default::default()), html);
    Ok(())
}
