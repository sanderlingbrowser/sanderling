/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use bytes::Bytes;
use data_url::DataUrl;
use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix, local_name, ns};
use js::context::{JSContext, NoGC};
use js::rust::HandleObject;
use net_traits::blob_url_store::UrlWithBlobClaim;
use net_traits::request::{Destination, RequestId};
use net_traits::{FetchMetadata, NetworkError, ResourceFetchTiming};
use script_bindings::cell::DomRefCell;
use servo_url::ServoUrl;
use style::attr::AttrValue;
use stylo_atoms::Atom;

use crate::dom::svg::svganimatedstring::SVGAnimatedString;
use crate::dom::bindings::codegen::Bindings::SVGImageElementBinding::SVGImageElementMethods;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::error::Error;
use crate::dom::bindings::refcounted::{Trusted, TrustedPromise};
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::bindings::str::DOMString;
use crate::dom::csp::{GlobalCspReporting, Violation};
use crate::dom::document::Document;
use crate::dom::element::attributes::storage::AttrRef;
use crate::dom::element::{
    AttributeMutation, Element, cors_setting_for_element, referrer_policy_for_element,
    reflect_cross_origin_attribute, reflect_referrer_policy_attribute, set_cross_origin_attribute,
};
use crate::dom::eventtarget::EventTarget;
use crate::dom::globalscope::GlobalScope;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::node::{BindContext, Node, NodeTraits};
use crate::dom::promise::Promise;
use crate::dom::{RootedPromise, TracedPromise};
use crate::dom::performance::performanceresourcetiming::InitiatorType;
use crate::dom::svg::svganimatedlength::{SVGAnimatedLength, svg_length_attributes};
use crate::dom::svg::svggraphicselement::SVGGraphicsElement;
use crate::dom::svg::svgsvgelement::SVGSVGElement;
use crate::event_loop::document_loader::LoadType;
use crate::fetch::fetch::{RequestWithGlobalScope, create_a_potential_cors_request_with_claim};
use crate::fetch::network_listener::{
    FetchResponseListener, ResourceTimingListener, submit_timing,
};

/// <https://svgwg.org/svg2-draft/embedded.html#Placement>
const DEFAULT_WIDTH: u32 = 300;
const DEFAULT_HEIGHT: u32 = 150;

/// Larger files are not drawn.
const MAX_SIZE: usize = 64 * 1024 * 1024;

/// Sanderling: the file that an `<image>` shows, if it has to be fetched. The library that draws SVG
/// reads `data:` URLs by itself.
#[derive(Default)]
enum Picture {
    /// There is no address, or not one to fetch.
    #[default]
    None,
    /// It is on its way, and these drawings wait for it.
    Loading(Vec<Trusted<SVGSVGElement>>),
    /// The address that stands for it in drawings. It is known as long as the file is kept here.
    Loaded(String, #[expect(unused)] Arc<Vec<u8>>),
    Failed,
}
use crate::dom::svg::svganimatedpreserveaspectratio::SVGAnimatedPreserveAspectRatio;

#[dom_struct]
pub(crate) struct SVGImageElement {
    svggraphicselement: SVGGraphicsElement,
    x: MutNullableDom<SVGAnimatedLength>,
    y: MutNullableDom<SVGAnimatedLength>,
    width: MutNullableDom<SVGAnimatedLength>,
    height: MutNullableDom<SVGAnimatedLength>,
    #[ignore_malloc_size_of = "Small, or shared with the drawings"]
    #[no_trace]
    picture: DomRefCell<Picture>,
    /// Counts the changes of the address, to know the answers that are out of date.
    generation: Cell<u32>,
    /// What `decode()` has returned while the picture is on its way.
    decode_promises: DomRefCell<Vec<TracedPromise>>,
    href: MutNullableDom<SVGAnimatedString>,
    preserve_aspect_ratio: MutNullableDom<SVGAnimatedPreserveAspectRatio>,
}

impl SVGImageElement {
    fn new_inherited(
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGImageElement {
        SVGImageElement {
            svggraphicselement: SVGGraphicsElement::new_inherited(local_name, prefix, document),
            x: Default::default(),
            y: Default::default(),
            width: Default::default(),
            height: Default::default(),
            picture: Default::default(),
            generation: Default::default(),
            decode_promises: Default::default(),
            href: Default::default(),
            preserve_aspect_ratio: Default::default(),
        }
    }

    pub(crate) fn new(
        cx: &mut js::context::JSContext,
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        proto: Option<HandleObject>,
    ) -> DomRoot<SVGImageElement> {
        Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(SVGImageElement::new_inherited(local_name, prefix, document)),
            document,
            proto,
        )
    }

    /// The address of the picture. `href` counts more than the older `xlink:href`.
    fn address(&self) -> Option<String> {
        let element = self.upcast::<Element>();
        element
            .get_attribute_string_value_with_namespace(&ns!(), &local_name!("href"))
            .or_else(|| {
                element.get_attribute_string_value_with_namespace(&ns!(xlink), &local_name!("href"))
            })
            .map(|address| address.trim().to_owned())
            .filter(|address| !address.is_empty())
    }

    /// Whether the picture comes from a file, and not from the address itself.
    pub(crate) fn fetches_picture(&self) -> bool {
        !matches!(*self.picture.borrow(), Picture::None)
    }

    /// What stands for the picture in a drawing, see `ImageCache::add_inline_svg_picture`. If it is
    /// not there yet, `svg` is drawn again when it is.
    pub(crate) fn picture_for(&self, svg: Option<&SVGSVGElement>) -> Option<String> {
        match &mut *self.picture.borrow_mut() {
            Picture::Loaded(address, _) => Some(address.clone()),
            Picture::Loading(waiting) => {
                if let Some(svg) = svg &&
                    !waiting.iter().any(|other| std::ptr::eq(&*other.root(), svg))
                {
                    waiting.push(Trusted::new(svg));
                }
                None
            },
            Picture::None | Picture::Failed => None,
        }
    }

    /// <https://svgwg.org/svg2-draft/linking.html#processingURL>
    fn update_picture(&self, cx: &mut JSContext) {
        // These were for the old address.
        self.settle_decode_promises(cx, false);

        let generation = self.generation.get().wrapping_add(1);
        self.generation.set(generation);
        *self.picture.borrow_mut() = Picture::None;

        // Documents that scripts only read fetch nothing. If this gets into another one, that does.
        let document = self.owner_document();
        if !document.is_active() {
            return;
        }
        let Some(address) = self.address() else {
            return;
        };
        if address.starts_with('#') {
            return;
        }
        let Ok(url) = document.encoding_parse_a_url(&address) else {
            *self.picture.borrow_mut() = Picture::Failed;
            self.queue_event(atom!("error"));
            return;
        };
        if url.scheme() == "data" {
            self.queue_event(atom!("load"));
            return;
        }
        let Ok(claimed_url) = UrlWithBlobClaim::for_url(url.clone()) else {
            *self.picture.borrow_mut() = Picture::Failed;
            self.queue_event(atom!("error"));
            return;
        };

        *self.picture.borrow_mut() = Picture::Loading(Vec::new());
        let global = self.owner_global();
        let request = create_a_potential_cors_request_with_claim(
            Some(document.webview_id()),
            claimed_url,
            Destination::Image,
            cors_setting_for_element(self.upcast()),
            None,
            global.get_referrer(),
        )
        .with_global_scope(&global)
        .referrer_policy(referrer_policy_for_element(self.upcast()));
        let listener = PictureListener {
            image: Trusted::new(self),
            document: Trusted::new(&document),
            generation,
            url: url.clone(),
            data: Vec::new(),
            is_too_large: false,
        };
        document.fetch_blocking(LoadType::Image(url), request, listener);
    }

    fn settle_decode_promises(&self, cx: &mut JSContext, is_loaded: bool) {
        if self.decode_promises.borrow().is_empty() {
            return;
        }
        let promises: Vec<TrustedPromise> = self
            .decode_promises
            .borrow()
            .iter()
            .map(|promise| TrustedPromise::from(&promise.root(cx)))
            .collect();
        self.decode_promises.safe_borrow_mut(cx.no_gc()).clear();
        self.owner_global()
            .task_manager()
            .dom_manipulation_task_source()
            .queue(task!(settle_decode_promises: move |cx| {
                for promise in promises {
                    let promise = promise.root(cx);
                    if is_loaded {
                        promise.resolve_native(cx, &());
                    } else {
                        promise.reject_error(cx, decode_error());
                    }
                }
            }));
    }

    fn queue_event(&self, name: Atom) {
        self.owner_global()
            .task_manager()
            .dom_manipulation_task_source()
            .queue_simple_event(self.upcast(), name);
    }

    /// Takes the file, or nothing if it could not be loaded, and lets the drawings that wait for it
    /// be drawn again.
    fn finish_picture(&self, no_gc: &NoGC, data: Option<Vec<u8>>) -> bool {
        let picture = data.map(Arc::new).and_then(|data| {
            let address = self
                .owner_window()
                .image_cache()
                .add_inline_svg_picture(&data)?;
            Some(Picture::Loaded(address, data))
        });
        let is_loaded = picture.is_some();
        let old = std::mem::replace(
            &mut *self.picture.borrow_mut(),
            picture.unwrap_or(Picture::Failed),
        );
        if is_loaded && let Picture::Loading(waiting) = old {
            for svg in waiting {
                svg.root().write_down_again(no_gc);
            }
        }
        is_loaded
    }
}

fn decode_error() -> Error {
    Error::Encoding(Some("The image could not be decoded".into()))
}

/// The file in a `data:` URL.
fn data_of_url(url: &ServoUrl) -> Option<Vec<u8>> {
    Some(DataUrl::process(url.as_str()).ok()?.decode_to_vec().ok()?.0)
}

fn has_scheme(address: &str, scheme: &str) -> bool {
    address
        .get(..scheme.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
}

/// Collects the file for an `<image>`.
struct PictureListener {
    image: Trusted<SVGImageElement>,
    /// The document whose `load` event waits for this. The element can be in another one by now.
    document: Trusted<Document>,
    generation: u32,
    url: ServoUrl,
    data: Vec<u8>,
    is_too_large: bool,
}

impl FetchResponseListener for PictureListener {
    fn process_request_body(&mut self, _: &GlobalScope, _: RequestId) {}

    // As for `<img>`, a picture that comes with an error status is a picture.
    fn process_response(
        &mut self,
        _: &mut JSContext,
        _: &GlobalScope,
        _: RequestId,
        _: Result<FetchMetadata, NetworkError>,
    ) {
    }

    fn process_response_chunk(
        &mut self,
        _: &mut JSContext,
        _: &GlobalScope,
        _: RequestId,
        chunk: Bytes,
    ) {
        if self.data.len() + chunk.len() > MAX_SIZE {
            self.is_too_large = true;
            self.data = Vec::new();
        }
        if !self.is_too_large {
            self.data.extend_from_slice(&chunk);
        }
    }

    fn process_response_eof(
        mut self,
        cx: &mut JSContext,
        global: &GlobalScope,
        _: RequestId,
        response: Result<(), NetworkError>,
        timing: ResourceFetchTiming,
    ) {
        let image = self.image.root();
        if image.generation.get() == self.generation {
            let data = std::mem::take(&mut self.data);
            let data = (response.is_ok() && !self.is_too_large).then_some(data);
            let is_loaded = image.finish_picture(cx.no_gc(), data);
            image.settle_decode_promises(cx, is_loaded);
            let event = if is_loaded {
                atom!("load")
            } else {
                atom!("error")
            };
            image.upcast::<EventTarget>().fire_event(cx, event);
        }
        let document = self.document.root();
        document.finish_load(LoadType::Image(self.url.clone()), cx);
        submit_timing(cx, global, &self, &response, &timing);
    }

    fn process_csp_violations(
        &mut self,
        cx: &mut JSContext,
        global: &GlobalScope,
        _: RequestId,
        violations: Vec<Violation>,
    ) {
        global.report_csp_violations(cx, violations, None, None);
    }
}

impl ResourceTimingListener for PictureListener {
    fn resource_timing_information(&self) -> (InitiatorType, ServoUrl) {
        (InitiatorType::LocalName("image".into()), self.url.clone())
    }
}

impl SVGImageElementMethods<crate::DomTypeHolder> for SVGImageElement {
    /// <https://svgwg.org/svg2-draft/embedded.html#__svg__SVGImageElement__crossOrigin>
    fn GetCrossOrigin(&self) -> Option<DOMString> {
        reflect_cross_origin_attribute(self.upcast::<Element>())
    }

    /// <https://svgwg.org/svg2-draft/embedded.html#__svg__SVGImageElement__crossOrigin>
    fn SetCrossOrigin(&self, cx: &mut JSContext, value: Option<DOMString>) {
        set_cross_origin_attribute(cx, self.upcast::<Element>(), value);
    }

    /// <https://svgwg.org/svg2-draft/embedded.html#__svg__SVGImageElement__referrerPolicy>
    fn ReferrerPolicy(&self) -> DOMString {
        reflect_referrer_policy_attribute(self.upcast::<Element>())
    }

    // <https://svgwg.org/svg2-draft/embedded.html#__svg__SVGImageElement__referrerPolicy>
    make_setter!(SetReferrerPolicy, "referrerpolicy");

    /// As for `<img>`: <https://html.spec.whatwg.org/multipage/#dom-img-decode>
    fn Decode(&self, cx: &mut JSContext) -> RootedPromise {
        let promise = Promise::new(cx, &self.global());
        let document = self.owner_document();
        let is_loaded = if !document.is_active() {
            Some(false)
        } else {
            match *self.picture.borrow() {
                Picture::Loading(_) => None,
                Picture::Loaded(..) => Some(true),
                Picture::Failed => Some(false),
                // The drawing reads `data:` URLs by itself, so nobody knows yet.
                Picture::None => Some(
                    self.address()
                        .filter(|address| has_scheme(address, "data:"))
                        .and_then(|address| document.encoding_parse_a_url(&address).ok())
                        .and_then(|url| data_of_url(&url))
                        .is_some_and(|data| {
                            self.owner_window()
                                .image_cache()
                                .add_inline_svg_picture(&Arc::new(data))
                                .is_some()
                        }),
                ),
            }
        };
        match is_loaded {
            Some(true) => promise.resolve_native(cx, &()),
            Some(false) => promise.reject_error(cx, decode_error()),
            None => self
                .decode_promises
                .safe_borrow_mut(cx.no_gc())
                .push(promise.to_traced()),
        }
        promise
    }

    /// <https://svgwg.org/svg2-draft/embedded.html#__svg__SVGImageElement__preserveAspectRatio>
    fn PreserveAspectRatio(&self, cx: &mut JSContext) -> DomRoot<SVGAnimatedPreserveAspectRatio> {
        self.preserve_aspect_ratio
            .or_init(|| SVGAnimatedPreserveAspectRatio::new(cx, self.upcast()))
    }

    /// <https://svgwg.org/svg2-draft/linking.html#__svg__SVGURIReference__href>
    fn Href(&self, cx: &mut JSContext) -> DomRoot<SVGAnimatedString> {
        self.href
            .or_init(|| SVGAnimatedString::new(cx, self.upcast(), html5ever::local_name!("href")))
    }

    svg_length_attributes! {
        X => x, Horizontal, "0";
        Y => y, Vertical, "0";
        Width => width, Horizontal, "0";
        Height => height, Vertical, "0";
    }
}

impl VirtualMethods for SVGImageElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGGraphicsElement>() as &dyn VirtualMethods)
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
        if attr.local_name() == &local_name!("href") &&
            matches!(attr.namespace(), &ns!() | &ns!(xlink)) &&
            // Without an address there is nothing to stop either.
            (matches!(mutation, AttributeMutation::Set(_)) || self.fetches_picture())
        {
            self.update_picture(cx);
        }
    }

    fn bind_to_tree(&self, cx: &mut JSContext, context: &BindContext) {
        if let Some(super_type) = self.super_type() {
            super_type.bind_to_tree(cx, context);
        }
        // It may come from a document that fetches nothing.
        if !self.fetches_picture() &&
            self.address()
                .is_some_and(|address| !has_scheme(&address, "data:"))
        {
            self.update_picture(cx);
        }
    }

    fn adopting_steps(&self, cx: &mut JSContext, old_document: &Document) {
        if let Some(super_type) = self.super_type() {
            super_type.adopting_steps(cx, old_document);
        }
        // The drawings of the new document do not know the picture.
        if self.fetches_picture() {
            self.update_picture(cx);
        }
    }

    fn attribute_affects_presentational_hints(&self, attr: AttrRef<'_>) -> bool {
        match attr.local_name() {
            &local_name!("width") | &local_name!("height") => true,
            _ => self
                .super_type()
                .unwrap()
                .attribute_affects_presentational_hints(attr),
        }
    }

    fn parse_plain_attribute(&self, name: &LocalName, value: DOMString) -> AttrValue {
        match *name {
            local_name!("width") => AttrValue::from_u32(value.into(), DEFAULT_WIDTH),
            local_name!("height") => AttrValue::from_u32(value.into(), DEFAULT_HEIGHT),
            _ => self
                .super_type()
                .unwrap()
                .parse_plain_attribute(name, value),
        }
    }
}
