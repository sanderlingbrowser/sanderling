/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use bytes::Bytes;
use content_security_policy::sandboxing_directive::SandboxingFlagSet;
use html5ever::{local_name, ns};
use js::context::{JSContext, NoGC};
use net_traits::blob_url_store::UrlWithBlobClaim;
use net_traits::request::{CredentialsMode, Initiator, RequestBuilder, RequestId, RequestMode};
use net_traits::{FetchMetadata, NetworkError, ResourceFetchTiming};
use num_traits::ToPrimitive;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use script_bindings::cell::DomRefCell;
use servo_url::ServoUrl;

use crate::dom::navigation::navigation::{NavigateSource, Outcome};
use crate::dom::activation::Activatable;
use crate::dom::bindings::codegen::Bindings::ElementBinding::ElementMethods;
use crate::dom::bindings::codegen::Bindings::EventBinding::EventMethods;
use crate::dom::bindings::codegen::Bindings::MouseEventBinding::MouseEventMethods;
use crate::dom::bindings::codegen::UnionTypes::TrustedHTMLOrTrustedScriptOrTrustedScriptURLOrString as TrustedTypeOrString;
use crate::dom::bindings::conversions::DerivedFrom;
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::str::{DOMString, USVString};
use crate::dom::csp::{GlobalCspReporting, Violation};
use crate::dom::element::attributes::storage::AttrRef;
use crate::dom::element::{AttributeMutation, Element};
use crate::dom::event::Event;
use crate::dom::eventtarget::EventTarget;
use crate::dom::globalscope::GlobalScope;
use crate::dom::html::htmlimageelement::HTMLImageElement;
use crate::dom::html::links::relations::follow_hyperlink;
use crate::dom::html::textual::htmlanchorelement::HTMLAnchorElement;
use crate::dom::links::relations::LinkRelations;
use crate::dom::mouseevent::MouseEvent;
use crate::dom::node::{Node, NodeTraits};
use crate::dom::performance::performanceresourcetiming::InitiatorType;
use crate::dom::svg::svgaelement::SVGAElement;
use crate::fetch::fetch::RequestWithGlobalScope;
use crate::fetch::network_listener::{FetchResponseListener, ResourceTimingListener};
use crate::dom::urlhelper::UrlHelper;
use crate::url::ensure_blob_referenced_by_url_is_kept_alive;

pub(crate) trait HyperlinkElement {
    fn get_url(&self) -> &DomRefCell<Option<UrlWithBlobClaim>>;
    fn relations(&self) -> LinkRelations;
}

/// <https://html.spec.whatwg.org/multipage/#htmlhyperlinkelementutils>
pub(crate) trait HyperlinkElementTraits {
    fn get_hash(&self, no_gc: &NoGC) -> USVString;
    fn set_hash(&self, cx: &mut JSContext, value: USVString);
    fn get_host(&self, no_gc: &NoGC) -> USVString;
    fn set_host(&self, cx: &mut JSContext, value: USVString);
    fn get_hostname(&self, no_gc: &NoGC) -> USVString;
    fn set_hostname(&self, cx: &mut JSContext, value: USVString);
    fn get_href(&self, no_gc: &NoGC) -> USVString;
    fn get_origin(&self, no_gc: &NoGC) -> USVString;
    fn get_password(&self, no_gc: &NoGC) -> USVString;
    fn set_password(&self, cx: &mut JSContext, value: USVString);
    fn get_pathname(&self, no_gc: &NoGC) -> USVString;
    fn set_pathname(&self, cx: &mut JSContext, value: USVString);
    fn get_port(&self, no_gc: &NoGC) -> USVString;
    fn set_port(&self, cx: &mut JSContext, value: USVString);
    fn get_protocol(&self, no_gc: &NoGC) -> USVString;
    fn set_protocol(&self, cx: &mut JSContext, value: USVString);
    fn get_search(&self, no_gc: &NoGC) -> USVString;
    fn set_search(&self, cx: &mut JSContext, value: USVString);
    fn get_username(&self, no_gc: &NoGC) -> USVString;
    fn set_url(&self, no_gc: &NoGC);
    fn set_username(&self, cx: &mut JSContext, value: USVString);
    fn update_href(&self, cx: &mut JSContext, url: String);
    fn reinitialize_url(&self, no_gc: &NoGC);
    fn attribute_mutated_for_hyperlinks(
        &self,
        no_gc: &NoGC,
        attr: AttrRef<'_>,
        mutation: AttributeMutation,
    );
    fn full_href_url_for_user_interface(&self) -> Option<ServoUrl>;
}

impl<T: HyperlinkElement + DerivedFrom<Element> + Castable + NodeTraits> HyperlinkElementTraits
    for T
{
    /// <https://html.spec.whatwg.org/multipage/#dom-hyperlink-hash>
    fn get_hash(&self, no_gc: &NoGC) -> USVString {
        // Step 1. Reinitialize url.
        self.reinitialize_url(no_gc);

        // Step 2. Let url be this's url.
        match *self.get_url().borrow() {
            // Step 3. If url is null, or url's fragment is either null or the empty string, return
            // the empty string.
            None => USVString(String::new()),
            Some(ref url) if url.fragment().is_none() || url.fragment() == Some("") => {
                USVString(String::new())
            },
            Some(ref url) => {
                // Step 4. Return "#", followed by url's fragment.
                UrlHelper::Hash(url)
            },
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-hyperlink-hash>
    fn set_hash(&self, cx: &mut JSContext, value: USVString) {
        // Step 1. Reinitialize url.
        self.reinitialize_url(cx.no_gc());

        // Step 2. Let url be this's url.
        // Step 3. If url is null, then return.
        let url = {
            let mut url = self.get_url().safe_borrow_mut(cx.no_gc());
            let Some(url) = url.as_mut() else {
                return;
            };

            // Step 4. If the given value is the empty string, set url's fragment to null.
            // Note this step is taken care of by UrlHelper::SetHash when the value is Some
            // Steps 5. Otherwise:
            // Step 5.1. Let input be the given value with a single leading "#" removed, if any.
            // Step 5.2. Set url's fragment to the empty string.
            // Note these steps are taken care of by UrlHelper::SetHash
            // Step 5.4.  Basic URL parse input, with url as url and fragment state as state
            // override.
            UrlHelper::SetHash(url, value);
            url.as_str().to_owned()
        };

        // Step 6. Update href.
        self.update_href(cx, url);
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-hyperlink-host>
    fn get_host(&self, no_gc: &NoGC) -> USVString {
        // Step 1. Reinitialize url.
        self.reinitialize_url(no_gc);

        // Step 2. Let url be this's url.
        match *self.get_url().borrow() {
            // Step 3. If url or url's host is null, return the empty string.
            None => USVString(String::new()),
            Some(ref url) => {
                if url.host().is_none() {
                    USVString(String::new())
                } else {
                    // Step 4. If url's port is null, return url's host, serialized.
                    // Step 5. Return url's host, serialized, followed by ":" and url's port,
                    // serialized.
                    UrlHelper::Host(url)
                }
            },
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-hyperlink-host>
    fn set_host(&self, cx: &mut JSContext, value: USVString) {
        // Step 1. Reinitialize url.
        self.reinitialize_url(cx.no_gc());

        // Step 2. Let url be this's url.
        let url = {
            let mut url = self.get_url().safe_borrow_mut(cx.no_gc());
            let url = match url.as_mut() {
                // Step 3. If url or url's host is null, return the empty string.
                Some(ref url) if url.cannot_be_a_base() => return,
                None => return,
                Some(url) => url,
            };

            // Step 4. Basic URL parse the given value, with url as url and host state as state
            // override.
            UrlHelper::SetHost(url, value);
            url.as_str().to_owned()
        };

        // Step 5. Update href.
        self.update_href(cx, url);
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-hyperlink-hostname>
    fn get_hostname(&self, no_gc: &NoGC) -> USVString {
        // Step 1. Reinitialize url.
        self.reinitialize_url(no_gc);

        // Step 2. Let url be this's url.
        match *self.get_url().borrow() {
            // Step 3. If url or url's host is null, return the empty string.
            None => USVString(String::new()),
            Some(ref url) => {
                // Step 4. Return url's host, serialized.
                UrlHelper::Hostname(url)
            },
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-hyperlink-hostname>
    fn set_hostname(&self, cx: &mut JSContext, value: USVString) {
        // Step 1. Reinitialize url.
        self.reinitialize_url(cx.no_gc());

        // Step 2. Let url be this's url.
        let url = {
            let mut url = self.get_url().safe_borrow_mut(cx.no_gc());
            let url = match url.as_mut() {
                // Step 3. If url is null or url has an opaque path, then return.
                None => return,
                Some(ref url) if url.cannot_be_a_base() => return,
                Some(url) => url,
            };

            // Step 4. Basic URL parse the given value, with url as url and hostname state as state
            // override.
            UrlHelper::SetHostname(url, value);
            url.as_str().to_owned()
        };

        // Step 5. Update href.
        self.update_href(cx, url);
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-hyperlink-href>
    fn get_href(&self, no_gc: &NoGC) -> USVString {
        // Step 1. Reinitialize url.
        self.reinitialize_url(no_gc);

        // Step 2. Let url be this's url.
        USVString(match *self.get_url().borrow() {
            None => {
                // Step 3. If url is null and this has no href content attribute, return the
                // empty string.
                // Step 4. Otherwise, if url is null, return this's href content attribute's value.
                self.upcast::<Element>()
                    .get_attribute_string_value(&local_name!("href"))
                    .unwrap_or_default()
            },
            // Step 5. Return url, serialized.
            Some(ref url) => url.as_str().to_owned(),
        })
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-hyperlink-origin>
    fn get_origin(&self, no_gc: &NoGC) -> USVString {
        // Step 1. Reinitialize url.
        self.reinitialize_url(no_gc);

        USVString(match *self.get_url().borrow() {
            // Step 2. If this's url is null, return the empty string.
            None => String::new(),
            // Step 3. Return the serialization of this's url's origin.
            Some(ref url) => url.origin().ascii_serialization().into_owned(),
        })
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-hyperlink-password>
    fn get_password(&self, no_gc: &NoGC) -> USVString {
        // Step 1. Reinitialize url.
        self.reinitialize_url(no_gc);

        // Step 2. Let url be this's url.
        match *self.get_url().borrow() {
            // Step 3. If url is null, then return the empty string.
            None => USVString(String::new()),
            // Steps 4. Return url's password.
            Some(ref url) => UrlHelper::Password(url),
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-hyperlink-password>
    fn set_password(&self, cx: &mut JSContext, value: USVString) {
        // Step 1. Reinitialize url.
        self.reinitialize_url(cx.no_gc());

        let url = {
            // Step 2. Let url be this's url.
            let mut url = self.get_url().safe_borrow_mut(cx.no_gc());
            let url = match url.as_mut() {
                // Step 3. If url is null or url cannot have a username/password/port, then return.
                None => return,
                Some(ref url) if url.host().is_none() || url.cannot_be_a_base() => return,
                Some(url) => url,
            };

            // Step 4. Set the password, given url and the given value.
            UrlHelper::SetPassword(url, value);
            url.as_str().to_owned()
        };

        // Step 5. Update href.
        self.update_href(cx, url);
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-hyperlink-pathname>
    fn get_pathname(&self, no_gc: &NoGC) -> USVString {
        // Step 1. Reinitialize url.
        self.reinitialize_url(no_gc);

        // Step 2. Let url be this's url.
        match *self.get_url().borrow() {
            // Step 3. If url is null, then return the empty string.
            None => USVString(String::new()),
            // Steps 4. Return the result of URL path serializing url.
            Some(ref url) => UrlHelper::Pathname(url),
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-hyperlink-pathname>
    fn set_pathname(&self, cx: &mut JSContext, value: USVString) {
        // Step 1. Reinitialize url.
        self.reinitialize_url(cx.no_gc());

        // Step 2. Let url be this's url.
        let url = {
            let mut url = self.get_url().safe_borrow_mut(cx.no_gc());
            let url = match url.as_mut() {
                // Step 3. If url is null or url has an opaque path, then return.
                None => return,
                Some(ref url) if url.cannot_be_a_base() => return,
                Some(url) => url,
            };

            // Step 4. Set url's path to the empty list.
            // Step 5. Basic URL parse the given value, with url as url and path start state as state override.
            UrlHelper::SetPathname(url, value);
            url.as_str().to_owned()
        };

        // Step 6. Update href.
        self.update_href(cx, url);
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-hyperlink-port>
    fn get_port(&self, no_gc: &NoGC) -> USVString {
        // Step 1. Reinitialize url.
        self.reinitialize_url(no_gc);

        // Step 2. Let url be this's url.
        match *self.get_url().borrow() {
            // Step 3. If url or url's port is null, return the empty string.
            None => USVString(String::new()),
            // Step 4. Return url's port, serialized.
            Some(ref url) => UrlHelper::Port(url),
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-hyperlink-port>
    fn set_port(&self, cx: &mut JSContext, value: USVString) {
        // Step 1. Reinitialize url.
        self.reinitialize_url(cx.no_gc());

        // Step 2. Let url be this's url.
        let url = {
            let mut url = self.get_url().safe_borrow_mut(cx.no_gc());
            let url = match url.as_mut() {
                // Step 3. If url is null or url cannot have a username/password/port, then return.
                // https://url.spec.whatwg.org/#cannot-have-a-username-password-port
                // > A URL cannot have a username/password/port if its host is
                // > null or the empty string, or its scheme is "file".
                None => return,
                Some(ref url)
                    if url.host().is_none() || url.cannot_be_a_base() || url.scheme() == "file" =>
                {
                    return;
                },
                Some(url) => url,
            };

            // Step 4. If the given value is the empty string, then set url's port to null.
            // Step 5. Otherwise, basic URL parse the given value, with url as url and port state as
            // state override.
            UrlHelper::SetPort(url, value);
            url.as_str().to_owned()
        };

        // Step 6. Update href.
        self.update_href(cx, url);
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-hyperlink-protocol>
    fn get_protocol(&self, no_gc: &NoGC) -> USVString {
        // Step 1. Reinitialize url.
        self.reinitialize_url(no_gc);

        match *self.get_url().borrow() {
            // Step 2. If this's url is null, return ":".
            None => USVString(":".to_owned()),
            // Step 3. Return this's url's scheme, followed by ":".
            Some(ref url) => UrlHelper::Protocol(url),
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-hyperlink-protocol>
    fn set_protocol(&self, cx: &mut JSContext, value: USVString) {
        // Step 1. Reinitialize url.
        self.reinitialize_url(cx.no_gc());

        let url = {
            let mut url = self.get_url().safe_borrow_mut(cx.no_gc());
            let url = match url.as_mut() {
                // Step 2. If this's url is null, then return.
                None => return,
                Some(url) => url,
            };

            // Step 3. Basic URL parse the given value, followed by ":", with this's url as url and
            // scheme start state as state override.
            UrlHelper::SetProtocol(url, value);
            url.as_str().to_owned()
        };

        // Step 4. Update href.
        self.update_href(cx, url);
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-hyperlink-search>
    fn get_search(&self, no_gc: &NoGC) -> USVString {
        // Step 1. Reinitialize url.
        self.reinitialize_url(no_gc);

        // Step 2. Let url be this's url.
        match *self.get_url().borrow() {
            // Step 3. If url is null, or url's query is either null or the empty string, return the
            // empty string.
            // Step 4. Return "?", followed by url's query.
            // Note: This is handled in UrlHelper::Search
            None => USVString(String::new()),
            Some(ref url) => UrlHelper::Search(url),
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-hyperlink-search>
    fn set_search(&self, cx: &mut JSContext, value: USVString) {
        // Step 1. Reinitialize url.
        self.reinitialize_url(cx.no_gc());

        // Step 2. Let url be this's url.
        let url = {
            let mut url = self.get_url().safe_borrow_mut(cx.no_gc());
            let url = match url.as_mut() {
                // Step 3. If url is null, terminate these steps.
                None => return,
                Some(url) => url,
            };

            // Step 4. If the given value is the empty string, set url's query to null.
            // Step 5. Otherwise:
            // Note: Inner steps are handled by UrlHelper::SetSearch
            UrlHelper::SetSearch(url, value);
            url.as_str().to_owned()
        };

        // Step 6. Update href.
        self.update_href(cx, url);
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-hyperlink-username>
    fn get_username(&self, no_gc: &NoGC) -> USVString {
        // Step 1. Reinitialize url.
        self.reinitialize_url(no_gc);

        match *self.get_url().borrow() {
            // Step 2. If this's url is null, return the empty string.
            None => USVString(String::new()),
            // Step 3. Return this's url's username.
            Some(ref url) => UrlHelper::Username(url),
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#concept-hyperlink-url-set>
    fn set_url(&self, no_gc: &NoGC) {
        // Step 1. Set this element's url to null.
        *self.get_url().safe_borrow_mut(no_gc) = None;

        // Changed for Sanderling: links in drawings can have `xlink:href`.
        let attribute = self.upcast::<Element>().link_address();

        // Step 2. If this element's href content attribute is absent, then return.
        let Some(attribute) = attribute else {
            return;
        };

        let document = self.owner_document();
        let global = self.owner_global();

        // Step 3. Let url be the result of encoding-parsing a URL given this element's href content
        // attribute's value, relative to this element's node document.
        let url = document.encoding_parse_a_url(&attribute);

        // Step 4. If url is not failure, then set this element's url to url.
        if let Ok(url) = url {
            *self.get_url().safe_borrow_mut(no_gc) =
                Some(ensure_blob_referenced_by_url_is_kept_alive(&global, url));
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-hyperlink-username>
    fn set_username(&self, cx: &mut JSContext, value: USVString) {
        // Step 1. Reinitialize url.
        self.reinitialize_url(cx.no_gc());

        // Step 2. Let url be this's url.
        let url = {
            let mut url = self.get_url().safe_borrow_mut(cx.no_gc());
            let url = match url.as_mut() {
                // Step 3. If url is null or url cannot have a username/password/port, then return.
                None => return,
                Some(ref url) if url.host().is_none() || url.cannot_be_a_base() => return,
                Some(url) => url,
            };

            // Step 4. Set the username, given url and the given value.
            UrlHelper::SetUsername(url, value);
            url.as_str().to_owned()
        };

        // Step 5. Update href.
        self.update_href(cx, url);
    }

    /// <https://html.spec.whatwg.org/multipage/#api-for-a-and-area-elements:update-href>
    fn update_href(&self, cx: &mut JSContext, url: String) {
        // > To update href for an HTMLAnchorElement or HTMLAreaElement element,
        // > set the element's href content attribute's value to the element's url, serialized.
        let element = self.upcast::<Element>();
        if element.is::<SVGAElement>() && !element.has_attribute(&local_name!("href")) {
            // The name is a valid one, so this cannot fail.
            _ = element.SetAttributeNS(
                cx,
                Some(DOMString::from(&*ns!(xlink))),
                DOMString::from("xlink:href"),
                TrustedTypeOrString::String(url.into()),
            );
            return;
        }
        element.set_string_attribute(
            cx,
            &local_name!("href"),
            DOMString::from(url),
        );
    }

    /// <https://html.spec.whatwg.org/multipage/#reinitialise-url>
    fn reinitialize_url(&self, no_gc: &NoGC) {
        // Step 1. If the element's url is non-null, its scheme is "blob", and it has an opaque
        // path, then terminate these steps.
        match *self.get_url().borrow() {
            Some(ref url) if url.scheme() == "blob" && url.cannot_be_a_base() => return,
            _ => (),
        }

        // Step 2. Set the url.
        self.set_url(no_gc);
    }

    /// <https://html.spec.whatwg.org/multipage/#api-for-a-and-area-elements:concept-element-attributes-change-ext>
    fn attribute_mutated_for_hyperlinks(
        &self,
        no_gc: &NoGC,
        attr: AttrRef<'_>,
        mutation: AttributeMutation,
    ) {
        // Step 1. If namespace is not null, then return.
        if attr.namespace() != &ns!() {
            return;
        }
        // Step 2. If oldValue equals value, then return.
        if mutation.old_value(attr) == mutation.new_value(attr).map(|value| value.to_string()) {
            return;
        }
        // Step 3. If localName is href, then set the url given element.
        if attr.local_name() == &local_name!("href") {
            self.set_url(no_gc);
        }
        // Step 4. If localName is href, referrerpolicy, or rel,
        // then consider speculative loads given element's node document.
        // TODO
    }

    /// Get the full URL of the `href` attribute of this hyperlink element, returning
    /// `None` if the URL could not be parsed against the `Document`'s base URL.
    fn full_href_url_for_user_interface(&self) -> Option<ServoUrl> {
        let href = self
            .upcast::<Element>()
            .link_address()?;
        self.owner_document()
            .base_url()
            .join(&href)
            .ok()
    }
}

impl<T: HyperlinkElement + DerivedFrom<Element> + Castable> Activatable for T {
    fn as_element(&self) -> &Element {
        self.upcast::<Element>()
    }

    /// <https://html.spec.whatwg.org/multipage/#links-created-by-a-and-area-elements%3Aactivation-behaviour>
    fn is_instance_activatable(&self) -> bool {
        // Step 1. If element has no href attribute, then return.
        self.as_element().link_address().is_some()
            // This is not specified, but is what browsers do. They disable any anchor
            // interaction if it is marked as contenteditable
            && !self.as_element().has_attribute(&local_name!("contenteditable"))
            // Sanderling: Nor do links in a text that is being edited.
            && !self.as_element().upcast::<Node>().is_editable_or_editing_host()
    }

    /// <https://html.spec.whatwg.org/multipage/#links-created-by-a-and-area-elements:activation-behaviour>
    fn activation_behavior(
        &self,
        cx: &mut js::context::JSContext,
        event: &Event,
        target: &EventTarget,
    ) {
        let element = self.as_element();

        // Step 3. If element is an a element, and event's target is an img
        // with an ismap attribute specified:
        let hyperlink_suffix = if (element.is::<HTMLAnchorElement>() || element.is::<SVGAElement>()) &&
            let Some(target_element) = target.downcast::<Element>() &&
            target.is::<HTMLImageElement>() &&
            target_element.has_attribute(&local_name!("ismap"))
        {
            // Step 3.2. If event's isTrusted attribute is initialized to true,
            // then set x to the distance in CSS pixels from the left edge of the image
            // to the location of the click, and set y to the distance in CSS pixels
            // from the top edge of the image to the location of the click.
            let (x, y) = if event.IsTrusted() {
                let target_node = target_element.upcast::<Node>();
                let rect = target_node.border_box(cx).unwrap_or_default();
                let mouse_event = event.downcast::<MouseEvent>().unwrap();

                (
                    // Step 3.3. If x is negative, set x to 0.
                    (mouse_event.ClientX().to_f32().unwrap() - rect.origin.x.to_f32_px()).max(0.0),
                    // Step 3.4. If y is negative, set y to 0.
                    (mouse_event.ClientY().to_f32().unwrap() - rect.origin.y.to_f32_px()).max(0.0),
                )
            } else {
                // Step 3.1. Let x and y be 0.
                Default::default()
            };

            // Step 3.5. Set hyperlinkSuffix to the concatenation of U+003F (?),
            // the value of x expressed as a base-ten integer using ASCII digits, U+002C (,),
            // and the value of y expressed as a base-ten integer using ASCII digits.
            Some(format!("?{},{}", x, y))
        } else {
            // Step 2. Let hyperlinkSuffix be null.
            None
        };

        // Step 4. Let userInvolvement be event's user navigation involvement.
        // TODO

        // Step 5. If the user has expressed a preference to download the hyperlink,
        // then set userInvolvement to "browser UI".
        // TODO

        // Step 6. If element has a download attribute,
        // or if the user has expressed a preference to download the hyperlink,
        // then download the hyperlink created by element with hyperlinkSuffix set
        // to hyperlinkSuffix and userInvolvement set to userInvolvement.
        if element.has_attribute(&local_name!("download")) &&
            download(cx, self, event.IsTrusted())
        {
            return;
        }

        // Step 7. Otherwise, follow the hyperlink created by element with hyperlinkSuffix
        // set to hyperlinkSuffix and userInvolvement set to userInvolvement.
        follow_hyperlink(
            cx,
            element,
            self.relations(),
            hyperlink_suffix,
            event.IsTrusted(),
        );
    }
}

/// <https://html.spec.whatwg.org/multipage/#downloading-hyperlinks>
///
/// Returns false for a link to another site, which cannot be told to save something and give it a
/// name. The link then works like any other.
fn download<T: HyperlinkElement + DerivedFrom<Element> + Castable>(
    cx: &mut js::context::JSContext,
    link: &T,
    is_user: bool,
) -> bool {
    let element = link.upcast::<Element>();
    let document = element.owner_document();
    if !document.is_fully_active() {
        return true;
    }
    if document.has_active_sandboxing_flag(
        SandboxingFlagSet::SANDBOXED_DOWNLOADS_BROWSING_CONTEXT_FLAG,
    ) {
        return true;
    }
    let global = element.owner_global();
    // As in `reinitialize_url`: the element holds on to a blob, which may have no address any more.
    let kept = link.get_url().borrow().clone();
    let url = kept.filter(|url| url.scheme() == "blob").or_else(|| {
        let href = element.link_address()?;
        let url = document.encoding_parse_a_url(&href).ok()?;
        Some(ensure_blob_referenced_by_url_is_kept_alive(&global, url))
    });
    let Some(mut url) = url else {
        return true;
    };
    let is_own = match url.scheme() {
        "blob" | "data" => true,
        "http" | "https" => *document.origin().immutable() == url.origin(),
        _ => false,
    };
    if !is_own {
        return false;
    }
    // Added for Sanderling: the page may want to do something else.
    if let Some(navigation) = document.window().existing_navigation() {
        let source = NavigateSource {
            is_user,
            element: Some(element),
            form_data: None,
        };
        let filename = element
            .get_attribute_string_value(&local_name!("download"))
            .unwrap_or_default();
        if navigation.fire_for_download(cx, &url.url(), source, filename) != Outcome::GoesOn {
            return true;
        }
    }
    // The network part takes the name from here. This part of an address is never sent.
    let name = element
        .get_attribute_string_value(&local_name!("download"))
        .filter(|name| !name.is_empty())
        .map(|name| utf8_percent_encode(&name, NON_ALPHANUMERIC).to_string());
    url.as_mut_url().set_fragment(name.as_deref());

    let request = RequestBuilder::new(
        Some(document.webview_id()),
        url.clone(),
        global.get_referrer(),
    )
    .initiator(Initiator::Download)
    .mode(RequestMode::NoCors)
    .credentials_mode(CredentialsMode::Include)
    .with_global_scope(&global);
    let task_source = global.task_manager().networking_task_source().into();
    global.fetch(request, DownloadListener { url: url.url() }, task_source);
    true
}

/// The content does not come here, see `download.rs` in servo-net.
struct DownloadListener {
    url: ServoUrl,
}

impl FetchResponseListener for DownloadListener {
    fn process_request_body(&mut self, _: &GlobalScope, _: RequestId) {}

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
        _: Bytes,
    ) {
    }

    fn process_response_eof(
        self,
        _: &mut JSContext,
        _: &GlobalScope,
        _: RequestId,
        _: Result<(), NetworkError>,
        _: ResourceFetchTiming,
    ) {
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

impl ResourceTimingListener for DownloadListener {
    fn resource_timing_information(&self) -> (InitiatorType, ServoUrl) {
        (InitiatorType::Other, self.url.clone())
    }
}
