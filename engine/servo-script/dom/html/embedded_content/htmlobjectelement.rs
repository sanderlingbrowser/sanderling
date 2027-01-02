/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::{Cell, Ref};
use std::default::Default;
use std::rc::Rc;

use app_units::Au;
use bytes::Bytes;
use dom_struct::dom_struct;
use euclid::default::Size2D;
use html5ever::{LocalName, Prefix, local_name};
use js::context::{JSContext, NoGC};
use js::rust::HandleObject;
use net_traits::fetch::fetch_controller::FetchController;
use net_traits::request::{CredentialsMode, Destination, RequestBuilder, RequestId};
use net_traits::{FetchMetadata, NetworkError, ResourceFetchTiming};
use pixels::RasterImage;
use script_bindings::cell::DomRefCell;
use servo_arc::Arc;
use servo_url::ServoUrl;
use style::attr::{AttrValue, LengthOrPercentageOrAuto};
use stylo_atoms::atom;

use crate::dom::bindings::codegen::Bindings::DocumentBinding::DocumentMethods;
use crate::dom::bindings::codegen::Bindings::HTMLIFrameElementBinding::HTMLIFrameElementMethods;
use crate::dom::bindings::codegen::Bindings::HTMLObjectElementBinding::HTMLObjectElementMethods;
use crate::dom::bindings::codegen::Bindings::HTMLSlotElementBinding::HTMLSlotElement_Binding::HTMLSlotElementMethods;
use crate::dom::bindings::codegen::Bindings::NodeBinding::Node_Binding::NodeMethods;
use crate::dom::bindings::codegen::Bindings::ShadowRootBinding::ShadowRoot_Binding::ShadowRootMethods;
use crate::dom::bindings::codegen::UnionTypes::ElementOrText;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot, LayoutDom, MutNullableDom};
use crate::dom::bindings::str::{DOMString, USVString};
use crate::dom::csp::{GlobalCspReporting, Violation};
use crate::dom::document::Document;
use crate::dom::element::attributes::storage::AttrRef;
use crate::dom::element::{AttributeMutation, Element};
use crate::dom::eventtarget::EventTarget;
use crate::dom::globalscope::GlobalScope;
use crate::dom::html::htmlelement::HTMLElement;
use crate::dom::html::htmlformelement::{FormControl, HTMLFormElement};
use crate::dom::html::htmliframeelement::HTMLIFrameElement;
use crate::dom::html::htmlslotelement::HTMLSlotElement;
use crate::dom::iterators::ShadowIncluding;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::node::{ChildrenMutation, Node, NodeDamage, NodeTraits, UnbindContext};
use crate::dom::performance::performanceresourcetiming::InitiatorType;
use crate::dom::shadowroot::ShadowRoot;
use crate::dom::shadowroot::ua_shadowroot::{CreateUAShadowRootForSelf, UAShadowRoot};
use crate::dom::svg::svgsvgelement::SVGSVGElement;
use crate::dom::text::Text;
use crate::dom::validation::Validatable;
use crate::dom::validitystate::ValidityState;
use crate::dom::windowproxy::WindowProxy;
use crate::event_loop::document_loader::{LoadBlocker, LoadType};
use crate::fetch::fetch::RequestWithGlobalScope;
use crate::fetch::network_listener::{self, FetchResponseListener, ResourceTimingListener};
use crate::url::ensure_blob_referenced_by_url_is_kept_alive;

#[dom_struct]
pub(crate) struct HTMLObjectElement {
    htmlelement: HTMLElement,
    #[no_trace]
    #[conditional_malloc_size_of]
    image: DomRefCell<Option<Arc<RasterImage>>>,
    form_owner: MutNullableDom<HTMLFormElement>,
    validity_state: MutNullableDom<ValidityState>,
    #[no_trace]
    state: Cell<State>,
    /// Our own `<img>` or `<iframe>` with the content.
    content: MutNullableDom<Element>,
    shadow_tree: DomRefCell<Option<ShadowTree>>,
    /// The size of an SVG document in here, which is the size of this element if the page does
    /// not say otherwise.
    #[no_trace]
    natural_size: Cell<Option<Size2D<f32>>>,
    /// Changes with every load, so that late answers are recognised.
    generation_id: Cell<u32>,
    load_blocker: DomRefCell<Option<LoadBlocker>>,
}

#[derive(Clone, Copy, Debug, Default, MallocSizeOf, PartialEq)]
enum State {
    /// In the fallback of an `<object>` that has not failed, or not in a page yet.
    #[default]
    Waiting,
    Loading,
    Content,
    ShownByLayout,
    /// The children are shown.
    Fallback,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum ContentKind {
    Image,
    /// Anything that can be a page.
    Document,
    Unsupported,
}

impl ContentKind {
    fn from_mime_type(mime_type: &str) -> Self {
        let mime_type = mime_type
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let Some((group, subtype)) = mime_type.split_once('/') else {
            return Self::Unsupported;
        };
        match (group, subtype) {
            _ if subtype.ends_with("+xml") => Self::Document,
            ("image", _) => Self::Image,
            ("text" | "audio" | "video", _) => Self::Document,
            ("application", "xml" | "json" | "javascript" | "pdf") => Self::Document,
            _ => Self::Unsupported,
        }
    }
}

#[derive(Clone, JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct ShadowTree {
    root: Dom<ShadowRoot>,
    /// Shows the children of the `<object>` while it is in the tree.
    slot: Dom<HTMLSlotElement>,
}

impl HTMLObjectElement {
    fn new_inherited(
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> HTMLObjectElement {
        HTMLObjectElement {
            htmlelement: HTMLElement::new_inherited(local_name, prefix, document),
            image: DomRefCell::new(None),
            form_owner: Default::default(),
            validity_state: Default::default(),
            state: Default::default(),
            content: Default::default(),
            shadow_tree: Default::default(),
            natural_size: Default::default(),
            generation_id: Default::default(),
            load_blocker: Default::default(),
        }
    }

    pub(crate) fn new(
        cx: &mut js::context::JSContext,
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        proto: Option<HandleObject>,
    ) -> DomRoot<HTMLObjectElement> {
        Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(HTMLObjectElement::new_inherited(
                local_name, prefix, document,
            )),
            document,
            proto,
        )
    }
}

impl HTMLObjectElement {
    /// The `<object>` that shows its content with `element`, if there is one.
    pub(crate) fn showing(element: &Element) -> Option<DomRoot<HTMLObjectElement>> {
        if !element.upcast::<Node>().is_in_ua_widget() {
            return None;
        }
        DomRoot::downcast::<HTMLObjectElement>(element.containing_shadow_root()?.Host())
    }

    fn frame(&self) -> Option<DomRoot<HTMLIFrameElement>> {
        self.content.get().and_then(DomRoot::downcast)
    }

    /// <https://html.spec.whatwg.org/multipage/#the-object-element:the-object-element-9>
    ///
    /// Finds out what the element refers to, and shows it with an element that is made for that
    /// kind of thing. If it cannot be shown, the children of the `<object>` are.
    fn update_content(&self, cx: &mut JSContext) {
        self.forget_load(cx);

        let node = self.upcast::<Node>();
        if !node.is_connected_with_browsing_context(cx.no_gc()) {
            return;
        }

        // An object in the fallback of another one is only needed when that one has failed.
        let is_needed = node
            .ancestors()
            .filter_map(DomRoot::downcast::<HTMLObjectElement>)
            .all(|object| object.state.get() == State::Fallback);
        if !is_needed {
            self.set_state(cx, State::Waiting);
            return;
        }

        let element = self.upcast::<Element>();
        let data = element
            .get_attribute_string_value(&local_name!("data"))
            .unwrap_or_default();
        let kind_from_type = element
            .get_attribute_string_value(&local_name!("type"))
            .filter(|value| !value.is_empty())
            .map(|value| ContentKind::from_mime_type(&value));
        if data.is_empty() || kind_from_type == Some(ContentKind::Unsupported) {
            self.set_state(cx, State::Fallback);
            return;
        }
        // Layout shows these without help.
        if kind_from_type.is_none() &&
            data.starts_with("data:image/") &&
            !data.starts_with("data:image/svg")
        {
            self.set_state(cx, State::ShownByLayout);
            return;
        }
        let document = self.owner_document();
        let Ok(url) = document.encoding_parse_a_url(&data) else {
            self.set_state(cx, State::Fallback);
            return;
        };

        self.set_state(cx, State::Loading);

        let global = self.owner_global();
        let request = RequestBuilder::new(
            Some(document.webview_id()),
            ensure_blob_referenced_by_url_is_kept_alive(&global, url.clone()),
            global.get_referrer(),
        )
        .destination(Destination::Object)
        .credentials_mode(CredentialsMode::Include)
        .use_url_credentials(true)
        .with_global_scope(&global);

        *self.load_blocker.safe_borrow_mut(cx.no_gc()) =
            Some(LoadBlocker::new(&document, LoadType::Subframe(url.clone())));
        let context = ObjectFetchContext {
            object: Trusted::new(self),
            generation_id: self.generation_id.get(),
            kind_from_type,
            url,
            fetch_controller: FetchController::new(
                request.id,
                false,
                self.global().core_resource_thread(),
            ),
        };
        document.fetch_background(request, context);
    }

    /// Makes sure that nothing that is still on its way changes this element any more.
    fn forget_load(&self, cx: &mut JSContext) {
        self.generation_id.set(self.generation_id.get() + 1);
        LoadBlocker::terminate(cx, &self.load_blocker);
    }

    /// Called when it is known what kind of thing `url` is.
    fn show(&self, cx: &mut JSContext, url: &ServoUrl, kind: ContentKind) {
        let local_name = match kind {
            ContentKind::Image => local_name!("img"),
            ContentKind::Document => local_name!("iframe"),
            ContentKind::Unsupported => {
                self.set_state(cx, State::Fallback);
                self.upcast::<EventTarget>().fire_event(cx, atom!("error"));
                return;
            },
        };
        let content = self.create_element_in_ua_shadowroot(cx, local_name);
        content.set_string_attribute(cx, &LocalName::from("-servo-object-content"), "".into());
        if kind == ContentKind::Document {
            let name = self.Name();
            if !name.is_empty() {
                content.set_atomic_attribute(cx, &local_name!("name"), name);
            }
        }
        content.set_string_attribute(cx, &local_name!("src"), url.as_str().into());
        self.set_state(cx, State::Content);

        let root = self.shadow_tree(cx).root.as_rooted();
        self.content.set(Some(&content));
        let _ = root
            .upcast::<Node>()
            .AppendChild(cx, content.upcast::<Node>());
    }

    /// Shows the content, the children, or nothing. The content itself is added by the caller.
    fn set_state(&self, cx: &mut JSContext, state: State) {
        let old_state = self.state.replace(state);
        self.natural_size.set(None);
        if let Some(content) = self.content.take() {
            content.upcast::<Node>().remove_self(cx);
        }

        // Most objects that cannot be shown are known as such right away. Their children are
        // shown as if this were any other element.
        let has_shadow_tree = self.shadow_tree.borrow().is_some();
        if has_shadow_tree || !matches!(state, State::Fallback | State::ShownByLayout) {
            let (root, slot) = {
                let shadow_tree = self.shadow_tree(cx);
                (shadow_tree.root.as_rooted(), shadow_tree.slot.as_rooted())
            };
            if state == State::Fallback {
                let _ = root.upcast::<Node>().AppendChild(cx, slot.upcast::<Node>());
                self.assign_children_to_slot(cx);
            } else {
                slot.upcast::<Node>().remove_self(cx);
            }
        }

        if old_state != state {
            self.update_size(cx);
        }

        if state == State::Fallback {
            let waiting: Vec<_> = self
                .upcast::<Node>()
                .traverse_preorder(ShadowIncluding::No)
                .skip(1)
                .filter_map(DomRoot::downcast::<HTMLObjectElement>)
                .filter(|object| object.state.get() == State::Waiting)
                .collect();
            for object in waiting {
                object.update_content(cx);
            }
        }
    }

    fn assign_children_to_slot(&self, cx: &mut JSContext) {
        let children = self
            .upcast::<Node>()
            .children()
            .filter_map(|child| {
                if let Some(element) = child.downcast::<Element>() {
                    return Some(ElementOrText::Element(DomRoot::from_ref(element)));
                }
                child
                    .downcast::<Text>()
                    .map(|text| ElementOrText::Text(DomRoot::from_ref(text)))
            })
            .collect();
        let slot = self.shadow_tree(cx).slot.as_rooted();
        slot.Assign(cx, children);
    }

    fn update_size(&self, cx: &mut JSContext) {
        self.upcast::<Element>().dirty_presentational_hints();
        self.upcast::<Node>().dirty(cx.no_gc(), NodeDamage::Style);
    }

    /// The document in the frame has loaded.
    pub(crate) fn content_loaded(&self, cx: &mut JSContext) {
        let natural_size = self
            .GetContentDocument()
            .and_then(|document| document.GetDocumentElement())
            .and_then(DomRoot::downcast::<SVGSVGElement>)
            .and_then(|svg| svg.natural_size())
            .map(Size2D::from);
        if self.natural_size.replace(natural_size) != natural_size {
            self.update_size(cx);
            if let Some(frame) = self.frame() {
                frame.set_natural_size(cx.no_gc(), natural_size);
            }
        }
        self.upcast::<EventTarget>().fire_event(cx, atom!("load"));
    }
}

impl UAShadowRoot<ShadowTree> for HTMLObjectElement {
    fn store_for_shadow_tree(&self, cx: &mut JSContext, shadow_root: DomRoot<ShadowRoot>) {
        let slot = self.create_element_in_ua_shadowroot(cx, local_name!("slot"));
        let slot = DomRoot::downcast::<HTMLSlotElement>(slot).unwrap();
        let _ = self
            .shadow_tree
            .safe_borrow_mut(cx.no_gc())
            .insert(ShadowTree {
                root: shadow_root.as_traced(),
                slot: slot.as_traced(),
            });
    }

    fn borrow_for_shadow_tree(&self) -> Ref<'_, Option<ShadowTree>> {
        self.shadow_tree.borrow()
    }
}

/// Asks what kind of thing an `<object>` refers to. The answer is in the headers, so the rest is
/// not read here.
struct ObjectFetchContext {
    object: Trusted<HTMLObjectElement>,
    generation_id: u32,
    kind_from_type: Option<ContentKind>,
    url: ServoUrl,
    fetch_controller: FetchController,
}

impl FetchResponseListener for ObjectFetchContext {
    fn process_request_body(&mut self, _: &GlobalScope, _: RequestId) {}

    fn process_response(
        &mut self,
        cx: &mut JSContext,
        _: &GlobalScope,
        _: RequestId,
        metadata: Result<FetchMetadata, NetworkError>,
    ) {
        self.fetch_controller.abort();

        let object = self.object.root();
        if self.generation_id != object.generation_id.get() {
            return;
        }

        let kind = match metadata {
            Ok(ref metadata) if metadata.metadata().status.in_range(200..300) => {
                let content_type = metadata
                    .metadata()
                    .content_type
                    .as_ref()
                    .map(|content_type| content_type.clone().into_inner().to_string())
                    // Servers send this when they do not know.
                    .filter(|content_type| content_type != "application/octet-stream");
                match content_type {
                    Some(content_type) => ContentKind::from_mime_type(&content_type),
                    None => self.kind_from_type.unwrap_or(ContentKind::Unsupported),
                }
            },
            _ => ContentKind::Unsupported,
        };
        object.show(cx, &self.url, kind);
        // By now the content delays the load event itself, if there is any.
        if self.generation_id == object.generation_id.get() {
            LoadBlocker::terminate(cx, &object.load_blocker);
        }
    }

    fn process_response_chunk(
        &mut self,
        _: &mut JSContext,
        _: &GlobalScope,
        _: RequestId,
        _: Bytes,
    ) {
    }

    fn process_response_eof(
        self,
        cx: &mut JSContext,
        global: &GlobalScope,
        _: RequestId,
        response: Result<(), NetworkError>,
        timing: ResourceFetchTiming,
    ) {
        network_listener::submit_timing(cx, global, &self, &response, &timing);
    }

    fn process_csp_violations(
        &mut self,
        cx: &mut JSContext,
        global: &GlobalScope,
        _request_id: RequestId,
        violations: Vec<Violation>,
    ) {
        global.report_csp_violations(cx, violations, None, None);
    }
}

impl ResourceTimingListener for ObjectFetchContext {
    fn resource_timing_information(&self) -> (InitiatorType, ServoUrl) {
        (
            InitiatorType::LocalName(local_name!("object")),
            self.url.clone(),
        )
    }
}

impl HTMLObjectElementMethods<crate::DomTypeHolder> for HTMLObjectElement {
    // https://html.spec.whatwg.org/multipage/#dom-object-align
    make_getter!(Align, "align");
    make_setter!(SetAlign, "align");

    // https://html.spec.whatwg.org/multipage/#dom-object-archive
    make_getter!(Archive, "archive");
    make_setter!(SetArchive, "archive");

    // https://html.spec.whatwg.org/multipage/#dom-object-code
    make_getter!(Code, "code");
    make_setter!(SetCode, "code");

    // https://html.spec.whatwg.org/multipage/#dom-object-declare
    make_bool_getter!(Declare, "declare");
    make_bool_setter!(SetDeclare, "declare");

    // https://html.spec.whatwg.org/multipage/#dom-object-standby
    make_getter!(Standby, "standby");
    make_setter!(SetStandby, "standby");

    // https://html.spec.whatwg.org/multipage/#dom-object-codebase
    make_url_getter!(CodeBase, "codebase");
    make_url_setter!(SetCodeBase, "codebase");

    // https://html.spec.whatwg.org/multipage/#dom-object-codetype
    make_getter!(CodeType, "codetype");
    make_setter!(SetCodeType, "codetype");

    // https://html.spec.whatwg.org/multipage/#dom-object-border
    make_getter!(Border, "border");
    make_setter!(SetBorder, "border");

    // https://html.spec.whatwg.org/multipage/#dom-object-data
    make_url_getter!(Data, "data");

    // https://html.spec.whatwg.org/multipage/#dom-object-data
    make_url_setter!(SetData, "data");

    // https://html.spec.whatwg.org/multipage/#dom-object-name
    make_getter!(Name, "name");

    // https://html.spec.whatwg.org/multipage/#dom-object-name
    make_atomic_setter!(SetName, "name");

    /// <https://html.spec.whatwg.org/multipage/#dom-object-contentdocument>
    fn GetContentDocument(&self) -> Option<DomRoot<Document>> {
        self.frame()?.GetContentDocument()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-object-contentwindow>
    fn GetContentWindow(&self) -> Option<DomRoot<WindowProxy>> {
        self.frame()?.GetContentWindow()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-media-getsvgdocument>
    fn GetSVGDocument(&self) -> Option<DomRoot<Document>> {
        self.GetContentDocument()
    }

    // https://html.spec.whatwg.org/multipage/#dom-object-type
    make_getter!(Type, "type");

    // https://html.spec.whatwg.org/multipage/#dom-object-type
    make_setter!(SetType, "type");

    // https://html.spec.whatwg.org/multipage/#dom-object-usemap
    make_getter!(UseMap, "usemap");

    // https://html.spec.whatwg.org/multipage/#dom-object-usemap
    make_setter!(SetUseMap, "usemap");

    // <https://html.spec.whatwg.org/multipage/#dom-object-width>
    make_getter!(Width, "width");
    // <https://html.spec.whatwg.org/multipage/#dom-object-width>
    make_dimension_setter!(SetWidth, "width");

    // <https://html.spec.whatwg.org/multipage/#dom-object-height>
    make_getter!(Height, "height");
    // <https://html.spec.whatwg.org/multipage/#dom-object-height>
    make_dimension_setter!(SetHeight, "height");

    // https://html.spec.whatwg.org/multipage/#dom-object-hspace
    make_dimension_uint_getter!(Hspace, "hspace");
    // https://html.spec.whatwg.org/multipage/#dom-object-hspace
    make_dimension_uint_setter!(SetHspace, "hspace");

    // https://html.spec.whatwg.org/multipage/#dom-object-vspace
    make_dimension_uint_getter!(Vspace, "vspace");
    // https://html.spec.whatwg.org/multipage/#dom-object-vspace
    make_dimension_uint_setter!(SetVspace, "vspace");

    /// <https://html.spec.whatwg.org/multipage/#dom-fae-form>
    fn GetForm(&self) -> Option<DomRoot<HTMLFormElement>> {
        self.form_owner()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-cva-willvalidate>
    fn WillValidate(&self, no_gc: &NoGC) -> bool {
        self.is_instance_validatable(no_gc)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-cva-validity>
    fn Validity(&self, cx: &mut JSContext) -> DomRoot<ValidityState> {
        self.validity_state(cx)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-cva-checkvalidity>
    fn CheckValidity(&self, cx: &mut JSContext) -> bool {
        self.check_validity(cx)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-cva-reportvalidity>
    fn ReportValidity(&self, cx: &mut JSContext) -> bool {
        self.report_validity(cx)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-cva-validationmessage>
    fn ValidationMessage(&self, cx: &mut JSContext) -> DOMString {
        self.validation_message(cx)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-cva-setcustomvalidity>
    fn SetCustomValidity(&self, cx: &mut JSContext, error: DOMString) {
        self.validity_state(cx).set_custom_error_message(cx, error);
    }
}

impl Validatable for HTMLObjectElement {
    fn as_element(&self) -> &Element {
        self.upcast()
    }

    fn validity_state(&self, cx: &mut JSContext) -> DomRoot<ValidityState> {
        self.validity_state
            .or_init(|| ValidityState::new(cx, &self.owner_window(), self.upcast()))
    }

    fn satisfies_constraints(&self) -> bool {
        let Some(validity_state) = self.validity_state.get() else {
            return true;
        };
        validity_state.invalid_flags().is_empty()
    }

    fn is_instance_validatable(&self, _no_gc: &NoGC) -> bool {
        // https://html.spec.whatwg.org/multipage/#the-object-element%3Abarred-from-constraint-validation
        false
    }
}

impl VirtualMethods for HTMLObjectElement {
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
        match *attr.local_name() {
            local_name!("data") | local_name!("type") => {
                if self.upcast::<Node>().is_connected() {
                    self.update_content(cx);
                }
            },
            local_name!("form") => {
                self.form_attribute_mutated(cx, mutation);
            },
            _ => {},
        }
    }

    fn post_connection_steps(&self, cx: &mut JSContext) {
        if let Some(super_type) = self.super_type() {
            super_type.post_connection_steps(cx);
        }
        self.update_content(cx);
    }

    fn unbind_from_tree(&self, cx: &mut JSContext, context: &UnbindContext) {
        if let Some(super_type) = self.super_type() {
            super_type.unbind_from_tree(cx, context);
        }
        self.forget_load(cx);
    }

    fn children_changed(&self, cx: &mut JSContext, mutation: &ChildrenMutation) {
        if let Some(super_type) = self.super_type() {
            super_type.children_changed(cx, mutation);
        }
        if self.state.get() == State::Fallback && self.shadow_tree.borrow().is_some() {
            self.assign_children_to_slot(cx);
        }
    }

    fn parse_plain_attribute(&self, name: &LocalName, value: DOMString) -> AttrValue {
        match *name {
            local_name!("width") |
            local_name!("height") |
            local_name!("hspace") |
            local_name!("vspace") => AttrValue::from_dimension(value.into()),
            _ => self
                .super_type()
                .unwrap()
                .parse_plain_attribute(name, value),
        }
    }

    fn attribute_affects_presentational_hints(&self, attr: AttrRef<'_>) -> bool {
        match attr.local_name() {
            &local_name!("width") |
            &local_name!("height") |
            &local_name!("hspace") |
            &local_name!("vspace") => true,
            _ => self
                .super_type()
                .unwrap()
                .attribute_affects_presentational_hints(attr),
        }
    }
}

impl FormControl for HTMLObjectElement {
    fn form_owner(&self) -> Option<DomRoot<HTMLFormElement>> {
        self.form_owner.get()
    }

    fn set_form_owner(&self, _cx: &mut JSContext, form: Option<&HTMLFormElement>) {
        self.form_owner.set(form);
    }

    fn to_html_element(&self) -> &HTMLElement {
        self.upcast::<HTMLElement>()
    }
}

impl LayoutDom<'_, HTMLObjectElement> {
    /// Whether the content is in a shadow tree. The element is then the box that it fills.
    pub(crate) fn shows_content(self) -> bool {
        self.unsafe_get().state.get() == State::Content
    }

    /// The size of the content, where that is known.
    pub(crate) fn natural_size(self) -> Option<Size2D<f32>> {
        self.unsafe_get().natural_size.get()
    }

    pub(crate) fn width(self) -> LengthOrPercentageOrAuto {
        let width = self
            .upcast::<Element>()
            .dimension_attr_value(local_name!("width"));
        match (width, self.natural_size()) {
            (LengthOrPercentageOrAuto::Auto, Some(natural_size)) => {
                LengthOrPercentageOrAuto::Length(match self.height() {
                    LengthOrPercentageOrAuto::Length(height) => {
                        height.scale_by(natural_size.width / natural_size.height)
                    },
                    _ => Au::from_f32_px(natural_size.width),
                })
            },
            (width, _) => width,
        }
    }

    pub(crate) fn height(self) -> LengthOrPercentageOrAuto {
        self.upcast::<Element>()
            .dimension_attr_value(local_name!("height"))
    }

    pub(crate) fn margin_right_left(self) -> LengthOrPercentageOrAuto {
        self.upcast::<Element>()
            .dimension_attr_value(local_name!("hspace"))
    }

    pub(crate) fn margin_top_bottom(self) -> LengthOrPercentageOrAuto {
        self.upcast::<Element>()
            .dimension_attr_value(local_name!("vspace"))
    }
}
