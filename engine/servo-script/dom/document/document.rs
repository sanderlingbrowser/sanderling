/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

#![cfg_attr(crown, allow(crown::jscontext_first_arg))]

use std::cell::{Cell, OnceCell, RefCell};
use std::cmp::Ordering;
use std::collections::hash_map::Entry::{Occupied, Vacant};
use std::collections::{HashMap, HashSet, VecDeque};
use std::default::Default;
use std::mem;
use std::ops::Deref;
use std::rc::Rc;
use std::str::FromStr;
use std::sync::{Arc as StdArc, LazyLock};
use std::time::Duration;

use atomic_refcell::{AtomicRef, AtomicRefCell};
use bitflags::bitflags;
use content_security_policy::sandboxing_directive::SandboxingFlagSet;
use content_security_policy::{CspList, Policy as CspPolicy, PolicyDisposition};
use cookie::SameSite;
use data_url::mime::Mime;
#[cfg(feature = "devtools")]
use devtools_traits::ScriptToDevtoolsControlMsg;
use dom_struct::dom_struct;
use embedder_traits::frame_features::{
    self, DeclaredFeatures, FrameFeature, FrameFeatures,
};
use embedder_traits::user_contents::UserScriptRunAt;
use embedder_traits::{
    AllowOrDeny, AnimationState, CustomHandlersAutomationMode, EmbedderMsg, Image, LoadStatus,
    Theme,
};
use encoding_rs::{Encoding, UTF_8};
use html5ever::{LocalName, QualName, local_name, ns};
use hyper_serde::Serde;
use indexmap::IndexSet;
use jiff::ZonedDateTime;
use js::context::{JSContext, NoGC};
use js::conversions::ToJSValConvertible;
use js::jsapi::{JSObject, NotifyAnimationActivity};
use js::jsval::UndefinedValue;
use js::realm::CurrentRealm;
use js::rust::{HandleObject, HandleValue, MutableHandleValue, document_all_value};
use layout_api::{
    QueryMsg,
    ContainerTimingRecord, LCPCandidate, PendingRestyle, ReflowGoal, ReflowPhasesRun,
    ReflowStatistics, RestyleReason, ScrollContainerQueryFlags, TrustedNodeAddress,
};
use malloc_size_of::MallocSizeOfOps;
use metrics::{InteractiveFlag, InteractiveWindow, ProgressiveWebMetrics};
use net_traits::CookieSource::NonHTTP;
use net_traits::CoreResourceMsg::{GetCookieStringForUrl, SetCookiesForUrl};
use net_traits::cookie_context::FramePlace;
use net_traits::cookie_text::parse_cookie;
use net_traits::image_cache::ImageCache;
use net_traits::policy_container::PolicyContainer;
use net_traits::pub_domains::{Site, is_pub_domain};
use net_traits::request::{
    InsecureRequestsPolicy, PreloadId, PreloadKey, PreloadedResources, RequestBuilder,
    UpgradeInsecureNavigations,
};
use net_traits::{ReferrerPolicy, ResourceFetchTiming};
use paint_api::ImageUpdate;
use paint_api::display_list::PaintTimingInfo;
use percent_encoding::percent_decode;
use profile_traits::mem::{Report, ReportKind};
use profile_traits::time::TimerMetadataFrameType;
use profile_traits::{generic_channel as profile_generic_channel, path};
use regex::bytes::Regex;
use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};
use script_bindings::trace::RootedTraceableBox;
use script_bindings::callback::{RootedCallback, ThisReflector};
use script_bindings::cell::{DomRefCell, Ref, RefMut};
use script_bindings::domstring::TracedDOMString;
use script_bindings::interfaces::DocumentHelpers;
use script_bindings::reflector::{DomObject, reflect_dom_object_with_proto};
use script_bindings::tasks::NonSendTaskBox;
use script_bindings::trace::CustomTraceable;
use script_traits::{DocumentActivity, ProgressiveWebMetricType};
use selectors::matching::ElementSelectorFlags;
use servo_arc::Arc;
use servo_base::cross_process_instant::CrossProcessInstant;
use servo_base::generic_channel::GenericSend;
use servo_base::id::{ContainerTimingID, LCPCandidateID, PipelineId, WebViewId};
use servo_base::{Epoch, generic_channel};
use servo_config::pref;
use servo_constellation_traits::{
    NavigationHistoryBehavior, PaintMetricEvent, ScriptToConstellationMessage,
};
use servo_media::ServoMedia;
use servo_url::{ImmutableOrigin, MutableOrigin, ServoUrl};
use style::attr::AttrValue;
use style::context::QuirksMode;
use style::dom::OpaqueNode;
use style::invalidation::element::restyle_hints::RestyleHint;
use style::invalidation::stylesheets::RuleChangeKind;
use style::selector_parser::{PseudoElement, Snapshot};
use style::shared_lock::{SharedRwLock, SharedRwLockReadGuard};
use style::str::{split_html_space_chars, str_join};
use style::stylesheet_set::DocumentStylesheetSet;
use style::stylesheets::scope_rule::ImplicitScopeRoot;
use style::stylesheets::{CssRule, Origin, OriginSet, Stylesheet};
use style::stylist::Stylist;
use stylo_atoms::Atom;
use time::Duration as TimeDuration;
use url::{Host, Position};
use webrender_api::ImageKey;

use crate::css::stylesheet_loader::StylesheetContextId;
use crate::css::stylesheet_set::StylesheetSetRef;
use crate::dom::ChildrenMutation;
use crate::dom::Promise;
use crate::dom::animation::Animation;
use crate::dom::animationtimeline::AnimationTimeline;
use crate::dom::attr::Attr;
use crate::dom::audio::audiocontext::AudioContext;
use crate::dom::beforeunloadevent::BeforeUnloadEvent;
use crate::dom::bindings::callback::{ExceptionHandling, TracedCallback};
use crate::dom::bindings::codegen::Bindings::AnimationFrameProviderBinding::FrameRequestCallback;
use crate::dom::bindings::codegen::Bindings::BeforeUnloadEventBinding::BeforeUnloadEvent_Binding::BeforeUnloadEventMethods;
use crate::dom::bindings::codegen::Bindings::DocumentBinding::{
    CaretPositionFromPointOptions, DocumentMethods, DocumentReadyState, DocumentVisibilityState,
    NamedPropertyValue,
};
use crate::dom::bindings::codegen::Bindings::ElementBinding::ScrollLogicalPosition;
use crate::dom::bindings::codegen::Bindings::EventBinding::Event_Binding::EventMethods;
use crate::dom::bindings::codegen::Bindings::HTMLDetailsElementBinding::HTMLDetailsElementMethods;
use crate::dom::bindings::codegen::Bindings::HTMLDocumentBinding::HTMLDocument_Binding;
use crate::dom::bindings::codegen::Bindings::HTMLElementBinding::HTMLElementMethods;
use crate::dom::bindings::codegen::Bindings::HTMLIFrameElementBinding::HTMLIFrameElement_Binding::HTMLIFrameElementMethods;
use crate::dom::bindings::codegen::Bindings::IntersectionObserverBinding::IntersectionObserverMethods;
#[cfg(any(feature = "webxr", feature = "gamepad"))]
use crate::dom::bindings::codegen::Bindings::NavigatorBinding::Navigator_Binding::NavigatorMethods;
use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::codegen::Bindings::NodeFilterBinding::NodeFilter;
use crate::dom::bindings::codegen::Bindings::PerformanceBinding::PerformanceMethods;
use crate::dom::bindings::codegen::Bindings::PermissionStatusBinding::PermissionName;
use crate::dom::bindings::codegen::Bindings::SelectionBinding::SelectionMethods;
use crate::dom::bindings::codegen::Bindings::SanitizerBinding::{
    SetHTMLOptions, SetHTMLUnsafeOptions,
};
use crate::dom::bindings::codegen::Bindings::WindowBinding::{ScrollBehavior, WindowMethods};
use crate::dom::bindings::codegen::Bindings::XPathEvaluatorBinding::XPathEvaluatorMethods;
use crate::dom::bindings::codegen::Bindings::XPathNSResolverBinding::XPathNSResolver;
use crate::dom::bindings::codegen::UnionTypes::{
    BooleanOrImportNodeOptions, NodeOrString, ParseHTMLUnsafeOptionsOrTrustedHTMLParserOptions,
    StringOrElementCreationOptions, TrustedHTMLOrString,
    ViewTransitionUpdateCallbackOrStartViewTransitionOptions,
};
use crate::dom::bindings::domname::{
    self, is_valid_attribute_local_name, is_valid_element_local_name, namespace_from_domstring,
};
use crate::dom::bindings::error::{Error, ErrorInfo, ErrorResult, Fallible};
use crate::dom::bindings::inheritance::{Castable, ElementTypeId, HTMLElementTypeId, NodeTypeId};
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::refcounted::Trusted;
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{
    Dom, DomRoot, LayoutDom, MutNullableDom, ToLayout, ToLayoutOptional, UnrootedDom,
};
use crate::dom::bindings::str::{DOMString, USVString};
use crate::dom::bindings::trace::{HashMapTracedValues, NoTrace};
use crate::dom::bindings::weakref::{DOMTracker, WeakRef, WeakRefVec};
use crate::dom::cdatasection::CDATASection;
use crate::dom::comment::Comment;
use crate::dom::compositionevent::CompositionEvent;
use crate::dom::css::cssstylesheet::CSSStyleSheet;
use crate::dom::css::fontfaceset::FontFaceSet;
use crate::dom::css::stylesheetlist::{StyleSheetList, StyleSheetListOwner};
use crate::dom::customelementregistry::{
    CustomElementReactionStack, CustomElementRegistry, RegistryState,
};
use crate::dom::element::create::create_element_for;
use crate::dom::customevent::CustomEvent;
use crate::dom::document::accessibility_data::AccessibilityData;
use crate::dom::document::animation_manager::AnimationManager;
use crate::dom::document::focus::{DocumentFocusHandler, FocusableArea};
use crate::dom::document::iframe_collection::IFrameCollection;
use crate::dom::document::tree_ordered_index_map::TreeOrderedIndexMap;
use crate::dom::document::websocket::WebSocket;
use crate::dom::document_embedder_controls::DocumentEmbedderControls;
use crate::dom::document_event_handler::DocumentEventHandler;
use crate::dom::document_overlay_handler::DocumentOverlayHandler;
use crate::dom::documentfragment::DocumentFragment;
use crate::dom::documentorshadowroot::{
    DocumentOrShadowRoot, ServoStylesheetInDocument, StylesheetSource,
};
use crate::dom::documenttimeline::DocumentTimeline;
use crate::dom::documenttype::DocumentType;
use crate::dom::domimplementation::DOMImplementation;
use crate::dom::domstringlist::DOMStringList;
use crate::dom::edit_history::EditHistory;
use crate::dom::spelling::Spelling;
use crate::dom::element::attributes::storage::AttrRef;
use crate::dom::element::directionality::Directions;
use crate::dom::element::{CustomElementCreationMode, Element, ElementCreator};
use crate::dom::event::{Event, EventBubbles, EventCancelable};
use crate::dom::eventtarget::EventTarget;
use crate::dom::execcommand::basecommand::{CommandName, DefaultSingleLineContainerName};
use crate::dom::execcommand::execcommands::DocumentExecCommandSupport;
use crate::dom::focusevent::FocusEvent;
use crate::dom::globalscope::GlobalScope;
use crate::dom::hashchangeevent::HashChangeEvent;
use crate::dom::history::History;
use crate::dom::html::form_controls::htmlinputelement::HTMLInputElement;
use crate::dom::htmlstreamparser::{HTMLStreamParser, parse_sanitized_document};
use crate::dom::html::htmlanchorelement::HTMLAnchorElement;
use crate::dom::html::htmlareaelement::HTMLAreaElement;
use crate::dom::html::htmlbaseelement::HTMLBaseElement;
use crate::dom::html::htmlcollection::{CollectionFilter, HTMLCollection};
use crate::dom::html::htmldetailselement::HTMLDetailsElement;
use crate::dom::html::htmlelement::HTMLElement;
use crate::dom::html::htmlembedelement::HTMLEmbedElement;
use crate::dom::html::htmlformelement::{FormControl, FormControlElementHelpers, HTMLFormElement};
use crate::dom::html::htmlheadelement::HTMLHeadElement;
use crate::dom::html::htmlhtmlelement::HTMLHtmlElement;
use crate::dom::html::htmliframeelement::HTMLIFrameElement;
use crate::dom::html::htmlimageelement::HTMLImageElement;
use crate::dom::html::htmlobjectelement::HTMLObjectElement;
use crate::dom::html::htmlmediaelement::HTMLMediaElement;
use crate::dom::wakelock::wakelocksentinel::WakeLockSentinel;
use crate::dom::html::htmlscriptelement::{HTMLScriptElement, ScriptResult, TracedScriptResult};
use crate::dom::html::htmltitleelement::HTMLTitleElement;
use crate::dom::html::htmlvideoelement::HTMLVideoElement;
use crate::dom::htmldetailselement::DetailsNameGroups;
use crate::dom::intersectionobserver::IntersectionObserver;
use crate::dom::iterators::ShadowIncluding;
use crate::dom::keyboardevent::KeyboardEvent;
use crate::dom::largestcontentfulpaint::LargestContentfulPaint;
use crate::dom::location::Location;
use crate::dom::messageevent::MessageEvent;
use crate::dom::mouseevent::MouseEvent;
use crate::dom::node::focus::FocusTrigger;
use crate::dom::node::treewalker::TreeWalker;
use crate::dom::node::virtualmethods::vtable_for;
use crate::dom::node::{Node, NodeDamage, NodeFlags, NodeTraits};
use crate::dom::nodeiterator::NodeIterator;
use crate::dom::nodelist::NodeList;
use crate::dom::pagetransitionevent::PageTransitionEvent;
use crate::dom::performance::performancecontainertiming::PerformanceContainerTiming;
use crate::dom::performance::performanceentry::PerformanceEntry;
use crate::dom::performance::performancepainttiming::PerformancePaintTiming;
use crate::dom::processinginstruction::ProcessingInstruction;
use crate::dom::caretposition::CaretPosition;
use crate::dom::range::Range;
use crate::dom::resizeobserver::{ResizeObservationDepth, ResizeObserver};
use crate::dom::rich_text::{Column, Composition};
use crate::dom::sanitizer::Sanitizer;
use crate::dom::selection::Selection;
use crate::dom::servoparser::ServoParser;
use crate::dom::shadowroot::shadowroot::ShadowRoot;
use crate::dom::window::scrolling::{AwaitedScrolls, OngoingScroll, SnappedBox};
use crate::dom::storageevent::StorageEvent;
use crate::dom::svg::sprite::SpriteFiles;
use crate::dom::svg::svgscriptelement::SVGScriptElement;
use crate::dom::svg::svgsvgelement::SVGSVGElement;
use crate::dom::text::Text;
use crate::dom::textevent::TextEvent;
use crate::dom::touchevent::TouchEvent as DomTouchEvent;
use crate::dom::touchlist::TouchList;
use crate::dom::trustedtypes::trustedhtml::TrustedHTML;
use crate::dom::trustedtypes::trustedhtmlparseroptions::UnvettedParserOptions;
use crate::dom::types::{HTMLCanvasElement, VisibilityStateEntry};
use crate::dom::uievent::UIEvent;
use crate::dom::navigationactivation::NavigationActivation;
use crate::dom::pagerevealevent::PageRevealEvent;
use crate::dom::pageswapevent::PageSwapEvent;
use crate::dom::viewtransition::ViewTransition;
use crate::dom::window::scrolling_box::{ScrollAxisState, ScrollingBox};
use crate::dom::window::{PerformReflow, Window};
use crate::dom::windowproxy::WindowProxy;
use crate::dom::xpathevaluator::XPathEvaluator;
use crate::dom::xpathexpression::XPathExpression;
use crate::dom::{FlatTreeParent, RootedPromise, WeakRangeVec};
use crate::event_loop::document_loader::{DocumentLoader, LoadType};
use crate::event_loop::known_cookies;
use crate::event_loop::recording::{self, Kind};
use crate::event_loop::script_thread::{ScriptThread, SharedRwLocks, with_script_thread};
use crate::event_loop::slow_steps::Step;
use crate::event_loop::timers::{OneshotTimerCallback, OneshotTimers};
use crate::fetch::fetch::DeferredFetchRecordInvokeState;
use crate::fetch::network_listener::FetchResponseListener;
use crate::mime::{APPLICATION, CHARSET};
use crate::dom::navigation::navigation::NavigateSource;
use crate::navigation::navigate;
use crate::runtime::script_runtime::compute_size;
use crate::scripting::script_module::{ModuleRequest, ModuleStatus};
use crate::tasks::task_manager::TaskManager;
use crate::tasks::task_source::TaskSourceName;
use crate::xpath::parse_expression;

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum FireMouseEventType {
    Move,
    Over,
    Out,
    Enter,
    Leave,
}

impl FireMouseEventType {
    pub(crate) fn as_str(&self) -> &str {
        match *self {
            FireMouseEventType::Move => "mousemove",
            FireMouseEventType::Over => "mouseover",
            FireMouseEventType::Out => "mouseout",
            FireMouseEventType::Enter => "mouseenter",
            FireMouseEventType::Leave => "mouseleave",
        }
    }
}

#[derive(JSTraceable, MallocSizeOf)]
pub(crate) struct RefreshRedirectDue {
    #[no_trace]
    pub(crate) url: ServoUrl,
    /// Whether the refresh originated from a `<meta>` element.
    pub(crate) from_meta_element: bool,
}

#[derive(Debug, Copy, Clone)]
pub(crate) enum AbortReason {
    PipelineExited,
    DocumentOpen,
    Destroy,
    StopLoading,
    Navigate,
}

#[derive(Debug)]
pub(crate) enum SetParserReason {
    AboutBlankComplete,
    ParsingHtmlDocument,
    ParsingHtmlScriptInput,
    ParsingHtmlFragment,
    ParsingXmlDocument,
    #[expect(dead_code)]
    // AbortReason is only read by the Debug impl.
    Abort(AbortReason),
    ParsingBytesChunk,
    FinishingParser,
}

/// An LCP candidate paired with its resolved element.
///
/// <https://www.w3.org/TR/largest-contentful-paint/#largest-contentful-paint-candidate>
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct LCPCandidateAndElement {
    /// <https://www.w3.org/TR/largest-contentful-paint/#largest-contentful-paint-candidate-element>
    element: Option<Dom<Element>>,
    #[no_trace]
    candidate: LCPCandidate,
}

impl js::gc::Rootable for LCPCandidateAndElement {}

/// A Container Timing update paired with its resolved elements, parked until paint
/// reports the time at which the frame carrying it was composited.
///
/// <https://wicg.github.io/container-timing/>
#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct ContainerTimingRecordAndElements {
    identifier: RefCell<String>,
    root_element: Dom<Element>,
    last_painted_element: Option<Dom<Element>>,
    #[no_trace]
    record: ContainerTimingRecord,
}

impl js::gc::Rootable for ContainerTimingRecordAndElements {}

impl RefreshRedirectDue {
    /// Step 13 of <https://html.spec.whatwg.org/multipage/#shared-declarative-refresh-steps>
    pub(crate) fn invoke(self, cx: &mut JSContext, global: &GlobalScope) {
        let window = global
            .downcast::<Window>()
            .expect("Queued a RefreshRedirectDue on a non-Window globalscope");

        // After the refresh has come due (as defined below),
        // if the user has not canceled the redirect and, if meta is given,
        // document's active sandboxing flag set does not have the sandboxed
        // automatic features browsing context flag set,
        // then navigate document's node navigable to urlRecord using document,
        // with historyHandling set to "replace".
        if self.from_meta_element &&
            window.Document().has_active_sandboxing_flag(
                SandboxingFlagSet::SANDBOXED_AUTOMATIC_FEATURES_BROWSING_CONTEXT_FLAG,
            )
        {
            return;
        }
        let load_data = window.load_data_for_document(self.url, window.pipeline_id());
        navigate(
            cx,
            window,
            NavigationHistoryBehavior::Replace,
            false,
            load_data,
            NavigateSource::default(),
        );
    }
}

#[derive(Clone, Copy, Debug, JSTraceable, MallocSizeOf, PartialEq)]
pub(crate) enum IsHTMLDocument {
    HTMLDocument,
    NonHTMLDocument,
}

#[derive(Clone, Copy, Default, MallocSizeOf, PartialEq)]
pub(crate) enum TheEndLoadingPhase {
    #[default]
    Initial,
    ProcessingDeferredScripts,
    ProcessingAsSoonAsPossibleScripts,
    WaitingForLoadEventBlockers,
    Done,
}

/// Information about a declarative refresh
#[derive(JSTraceable, MallocSizeOf)]
pub(crate) enum DeclarativeRefresh {
    PendingLoad {
        #[no_trace]
        url: ServoUrl,
        time: u64,
        /// Whether the refresh originated from a `<meta>` element.
        from_meta_element: bool,
    },
    CreatedAfterLoad,
}

#[derive(JSTraceable, MallocSizeOf, PartialEq)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct PendingScrollEvent {
    /// The target of this pending scroll event.
    target: Dom<EventTarget>,
    /// The kind of event.
    #[no_trace]
    event: Atom,
}

impl PendingScrollEvent {
    fn equivalent(&self, target: &EventTarget, event: &Atom) -> bool {
        &*self.target == target && self.event == *event
    }
}

/// Reasons why a [`Document`] might need a rendering update that is otherwise
/// untracked via other [`Document`] properties.
#[derive(Clone, Copy, Debug, Default, JSTraceable, MallocSizeOf)]
pub(crate) struct RenderingUpdateReason(u8);

bitflags! {
    impl RenderingUpdateReason: u8 {
        /// When a `ResizeObserver` starts observing a target, this becomes true, which in turn is a
        /// signal to the [`ScriptThread`] that a rendering update should happen.
        const ResizeObserverStartedObservingTarget = 1 << 0;
        /// When an `IntersectionObserver` starts observing a target, this becomes true, which in turn is a
        /// signal to the [`ScriptThread`] that a rendering update should happen.
        const IntersectionObserverStartedObservingTarget = 1 << 1;
        /// All web fonts have loaded and `fonts.ready` promise has been fulfilled. We want to trigger
        /// one more rendering update possibility after this happens, so that any potential screenshot
        /// reflects the up-to-date contents.
        const FontReadyPromiseFulfilled = 1 << 2;
        /// Added for Sanderling: scripts have changed animations, or have to hear of them.
        const AnimationsChanged = 1 << 3;
        /// Added for Sanderling: a view transition begins or goes on.
        const ViewTransition = 1 << 4;
    }
}

/// <https://html.spec.whatwg.org/multipage/#document-load-timing-info>
#[derive(Clone, Debug, Default, MallocSizeOf)]
pub(crate) struct NavigationTiming {
    pub(crate) dom_loading: Cell<Option<CrossProcessInstant>>,
    /// <https://html.spec.whatwg.org/multipage/#navigation-start-time>
    pub(crate) navigation_start: Cell<Option<CrossProcessInstant>>,
    /// <https://html.spec.whatwg.org/multipage/#unload-event-start-time>
    pub(crate) unload_event_start: Cell<Option<CrossProcessInstant>>,
    /// <https://html.spec.whatwg.org/multipage/#unload-event-end-time>
    pub(crate) unload_event_end: Cell<Option<CrossProcessInstant>>,
    /// <https://html.spec.whatwg.org/multipage/#dom-interactive-time>
    pub(crate) dom_interactive: Cell<Option<CrossProcessInstant>>,
    /// <https://html.spec.whatwg.org/multipage/#dom-content-loaded-event-start-time>
    pub(crate) dom_content_loaded_event_start: Cell<Option<CrossProcessInstant>>,
    /// <https://html.spec.whatwg.org/multipage/#dom-content-loaded-event-end-time>
    pub(crate) dom_content_loaded_event_end: Cell<Option<CrossProcessInstant>>,
    /// <https://html.spec.whatwg.org/multipage/#dom-complete-time>
    pub(crate) dom_complete: Cell<Option<CrossProcessInstant>>,
    /// <https://html.spec.whatwg.org/multipage/#load-event-start-time>
    pub(crate) load_event_start: Cell<Option<CrossProcessInstant>>,
    /// <https://html.spec.whatwg.org/multipage/#load-event-end-time>
    pub(crate) load_event_end: Cell<Option<CrossProcessInstant>>,
    /// Servo-only timing for when top-level content (not iframes) is complete
    pub(crate) top_level_dom_complete: Cell<Option<CrossProcessInstant>>,
}

/// Added for Sanderling: how far a page that is loading has come with the fragment of its address.
#[derive(Clone, Copy, Default, MallocSizeOf, PartialEq)]
enum FragmentScroll {
    #[default]
    Waiting,
    /// It was scrolled to here.
    At(f32, f32),
    Done,
}

/// <https://dom.spec.whatwg.org/#document>
#[dom_struct]
pub(crate) struct Document {
    node: Node,
    document_or_shadow_root: DocumentOrShadowRoot,
    window: Dom<Window>,
    implementation: MutNullableDom<DOMImplementation>,
    #[no_trace]
    content_type: Mime,
    last_modified: Option<String>,
    #[no_trace]
    encoding: Cell<&'static Encoding>,
    has_browsing_context: bool,
    is_html_document: bool,
    #[no_trace]
    activity: Cell<DocumentActivity>,
    /// <https://html.spec.whatwg.org/multipage/#the-document%27s-address>
    #[no_trace]
    url: AtomicRefCell<ServoUrl>,
    /// <https://html.spec.whatwg.org/multipage/#concept-document-about-base-url>
    #[no_trace]
    about_base_url: DomRefCell<Option<ServoUrl>>,
    #[ignore_malloc_size_of = "defined in selectors"]
    #[no_trace]
    quirks_mode: Cell<QuirksMode>,
    /// A helper used to process and store data related to input event handling.
    event_handler: DocumentEventHandler,
    /// A helper used to process and store data related to focus handling.
    focus_handler: DocumentFocusHandler,
    /// A helper used to process and store data related to overlays.
    overlay_handler: OnceCell<DocumentOverlayHandler>,
    /// Sanderling: <https://w3c.github.io/picture-in-picture/#dom-documentorshadowroot-pictureinpictureelement>
    small_window_video: MutNullableDom<HTMLVideoElement>,
    /// A helper to handle showing and hiding user interface controls in the embedding layer.
    embedder_controls: DocumentEmbedderControls,
    id_map: TreeOrderedIndexMap,
    name_map: TreeOrderedIndexMap,
    tag_map: DomRefCell<HashMapTracedValues<LocalName, Dom<HTMLCollection>, FxBuildHasher>>,
    tagns_map: DomRefCell<HashMapTracedValues<QualName, Dom<HTMLCollection>, FxBuildHasher>>,
    classes_map: DomRefCell<HashMapTracedValues<Vec<Atom>, Dom<HTMLCollection>>>,
    /// Sanderling: what is behind `document.all`.
    all: MutNullableDom<HTMLCollection>,
    images: MutNullableDom<HTMLCollection>,
    embeds: MutNullableDom<HTMLCollection>,
    links: MutNullableDom<HTMLCollection>,
    forms: MutNullableDom<HTMLCollection>,
    scripts: MutNullableDom<HTMLCollection>,
    anchors: MutNullableDom<HTMLCollection>,
    applets: MutNullableDom<HTMLCollection>,
    /// Information about the `<iframes>` in this [`Document`].
    iframes: IFrameCollection,
    /// Shared locks used for style attributes, author-origin stylesheets, and user and
    /// user agent stylesheets in this document. Can be acquired once for accessing many
    /// objects. This is shared with the owning [`ScriptThread`].
    #[no_trace]
    shared_style_locks: SharedRwLocks,
    /// List of stylesheets associated with nodes in this document. |None| if the list needs to be refreshed.
    #[custom_trace]
    stylesheets: DomRefCell<DocumentStylesheetSet<ServoStylesheetInDocument>>,
    /// Sanderling: whether stylesheets have changed since the last reflow in a way that layout does
    /// not know, so that every element needs new styles.
    has_unknown_stylesheet_changes: Cell<bool>,
    stylesheet_list: MutNullableDom<StyleSheetList>,
    ready_state: Cell<DocumentReadyState>,
    /// The script element that is currently executing.
    current_script: MutNullableDom<Element>,
    #[no_trace]
    current_the_end_loading_phase: Cell<TheEndLoadingPhase>,
    /// <https://html.spec.whatwg.org/multipage/#pending-parsing-blocking-script>
    pending_parsing_blocking_script: DomRefCell<Option<PendingScript>>,
    /// <https://html.spec.whatwg.org/multipage/#script-blocking-style-sheet-set>
    /// > A Document has a script-blocking style sheet set, which is an ordered set, initially empty.
    script_blocking_stylesheet_set: DomRefCell<IndexSet<StylesheetContextId>>,
    /// Number of elements that block the rendering of the page.
    /// <https://html.spec.whatwg.org/multipage/#implicitly-potentially-render-blocking>
    render_blocking_element_count: Cell<u32>,
    /// <https://html.spec.whatwg.org/multipage/#list-of-scripts-that-will-execute-when-the-document-has-finished-parsing>
    deferred_scripts: PendingInOrderScriptVec,
    /// <https://html.spec.whatwg.org/multipage/#list-of-scripts-that-will-execute-in-order-as-soon-as-possible>
    asap_in_order_scripts_list: PendingInOrderScriptVec,
    /// <https://html.spec.whatwg.org/multipage/#set-of-scripts-that-will-execute-as-soon-as-possible>
    asap_scripts_set: DomRefCell<Vec<Dom<HTMLScriptElement>>>,
    /// <https://html.spec.whatwg.org/multipage/#animation-frame-callback-identifier>
    /// Current identifier of animation frame callback
    animation_frame_ident: Cell<u32>,
    /// <https://html.spec.whatwg.org/multipage/#list-of-animation-frame-callbacks>
    /// List of animation frame callbacks
    animation_frame_list: DomRefCell<VecDeque<(u32, Option<AnimationFrameCallback>)>>,
    /// Whether we're in the process of running animation callbacks.
    ///
    /// Tracking this is not necessary for correctness. Instead, it is an optimization to avoid
    /// sending needless `ChangeRunningAnimationsState` messages to `Paint`.
    running_animation_callbacks: Cell<bool>,
    /// Tracks all outstanding loads related to this document.
    loader: DomRefCell<DocumentLoader>,
    /// The current active HTML parser, to allow resuming after interruptions.
    current_parser: MutNullableDom<ServoParser>,
    /// The cached first `base` element with an `href` attribute.
    base_element: MutNullableDom<HTMLBaseElement>,
    /// The cached first `base` element, used for its target (doesn't need a href)
    target_base_element: MutNullableDom<HTMLBaseElement>,
    /// This field is set to the document itself for inert documents.
    /// <https://html.spec.whatwg.org/multipage/#appropriate-template-contents-owner-document>
    appropriate_template_contents_owner_document: MutNullableDom<Document>,
    /// Information on elements needing restyle to ship over to layout when the
    /// time comes.
    pending_restyles: DomRefCell<FxHashMap<Dom<Element>, NoTrace<PendingRestyle>>>,
    /// Sanderling: the inputs whose shadow trees are made before the next layout.
    late_shadow_trees: DomRefCell<FxHashSet<Dom<HTMLInputElement>>>,
    /// Sanderling: the elements that take their direction from their text.
    directions: Directions,
    /// Sanderling: nodes whose children have changed since the last reflow, where a `:has()`
    /// may have looked.
    parents_changed_for_has_selectors: DomRefCell<FxHashSet<Dom<Node>>>,
    /// Sanderling: nodes that were moved with `moveBefore()` since the last reflow.
    nodes_moved_for_has_selectors: DomRefCell<Vec<Dom<Node>>>,
    /// A collection of reasons that the [`Document`] needs to be restyled at the next
    /// opportunity for a reflow. If this is empty, then the [`Document`] does not need to
    /// be restyled.
    #[no_trace]
    needs_restyle: Cell<RestyleReason>,
    /// Changed for Sanderling: whether the next reflow has to dirty all nodes first, because the
    /// fonts changed. Pages often load several fonts at about the same time.
    fonts_changed: Cell<bool>,
    /// The document's origin.
    #[no_trace]
    origin: DomRefCell<MutableOrigin>,
    /// <https://html.spec.whatwg.org/multipage/#dom-document-referrer>
    referrer: Option<String>,
    /// <https://html.spec.whatwg.org/multipage/#target-element>
    target_element: MutNullableDom<Element>,
    /// <https://html.spec.whatwg.org/multipage/#concept-document-policy-container>
    #[no_trace]
    #[conditional_malloc_size_of]
    policy_container: DomRefCell<StdArc<PolicyContainer>>,
    /// Whether the document's agent cluster is origin-keyed, requested with the
    /// `Origin-Agent-Cluster: ?1` response header. When set, `document.domain` must not relax the
    /// origin. <https://html.spec.whatwg.org/multipage/#origin-keyed-agent-clusters>
    origin_keyed: Cell<bool>,
    /// <https://html.spec.whatwg.org/multipage/#map-of-preloaded-resources>
    #[no_trace]
    preloaded_resources: DomRefCell<PreloadedResources>,
    /// <https://html.spec.whatwg.org/multipage/#ignore-destructive-writes-counter>
    ignore_destructive_writes_counter: Cell<u32>,
    /// <https://html.spec.whatwg.org/multipage/#ignore-opens-during-unload-counter>
    ignore_opens_during_unload_counter: Cell<u32>,
    /// The number of spurious `requestAnimationFrame()` requests we've received.
    ///
    /// A rAF request is considered spurious if nothing was actually reflowed.
    spurious_animation_frames: Cell<u8>,

    /// Map from ID to set of form control elements that have that ID as
    /// their 'form' content attribute. Used to reset form controls
    /// whenever any element with the same ID as the form attribute
    /// is inserted or removed from the document.
    /// See <https://html.spec.whatwg.org/multipage/#form-owner>
    /// It is safe to use FxBuildHasher here as Atoms are in the string_cache
    form_id_listener_map:
        DomRefCell<HashMapTracedValues<Atom, HashSet<Dom<Element>>, FxBuildHasher>>,
    #[no_trace]
    interactive_time: DomRefCell<ProgressiveWebMetrics>,
    #[no_trace]
    tti_window: DomRefCell<InteractiveWindow>,
    /// <https://html.spec.whatwg.org/multipage/#throw-on-dynamic-markup-insertion-counter>
    throw_on_dynamic_markup_insertion_counter: Cell<u64>,
    /// <https://html.spec.whatwg.org/multipage/#page-showing>
    page_showing: Cell<bool>,
    /// Whether the document is salvageable.
    salvageable: Cell<bool>,
    /// Whether the document was aborted with an active parser
    active_parser_was_aborted: Cell<bool>,
    /// Whether the unload event has already been fired.
    fired_unload: Cell<bool>,
    /// List of responsive images
    responsive_images: DomRefCell<Vec<Dom<HTMLImageElement>>>,

    /// [`NavigationTiming`] information for this [`Document`].
    /// <https://html.spec.whatwg.org/multipage/#load-timing-info>
    #[no_trace]
    #[conditional_malloc_size_of]
    navigation_timing: Rc<NavigationTiming>,

    /// A [`ResourceFetchTiming`] that holds timing information for this [`Document`].
    #[no_trace]
    resource_fetch_timing: RefCell<Option<ResourceFetchTiming>>,

    /// Number of outstanding requests to prevent JS or layout from running.
    script_and_layout_blockers: Cell<u32>,
    /// List of tasks to execute as soon as last script/layout blocker is removed.
    #[ignore_malloc_size_of = "Measuring trait objects is hard"]
    delayed_tasks: DomRefCell<VecDeque<Box<dyn NonSendTaskBox>>>,
    /// <https://html.spec.whatwg.org/multipage/#completely-loaded>
    completely_loaded: Cell<bool>,
    /// Set of shadow roots connected to the document tree.
    shadow_roots: DomRefCell<FxHashSet<Dom<ShadowRoot>>>,
    /// Whether any of the shadow roots need the stylesheets flushed.
    shadow_roots_styles_changed: Cell<bool>,
    /// List of registered media controls.
    /// We need to keep this list to allow the media controls to
    /// access the "privileged" document.servoGetMediaControls(id) API,
    /// where `id` needs to match any of the registered ShadowRoots
    /// hosting the media controls UI.
    media_controls: DomRefCell<HashMap<String, Dom<ShadowRoot>>>,
    /// A set of dirty HTML canvas elements that need their WebRender images updated the
    /// next time the rendering is updated.
    dirty_canvases: DomRefCell<Vec<Dom<HTMLCanvasElement>>>,
    /// Whether an inline `<svg>` was drawn again since the last frame.
    has_redrawn_inline_svg: Cell<bool>,
    /// Added for Sanderling: images of `<svg>` elements that are being drawn for the next frame.
    #[no_trace]
    inline_svgs_being_drawn: RefCell<Vec<ImageKey>>,
    /// Sanderling: inline `<svg>` elements that changed, to be drawn when the rendering is updated.
    undrawn_inline_svgs: DomRefCell<Vec<Dom<SVGSVGElement>>>,
    /// Sanderling: inline `<svg>` elements that look different if their box has another size, more
    /// than by being scaled.
    sized_inline_svgs: DomRefCell<Vec<Dom<SVGSVGElement>>>,
    /// Sanderling: the scripts in inline `<svg>` elements that the parser has read to their end,
    /// and that have not run yet.
    finished_svg_scripts: DomRefCell<Vec<Dom<SVGScriptElement>>>,
    /// Sanderling: the open streams of `streamHTML()` and its relatives, which end with this.
    #[no_trace]
    html_streams: DomRefCell<WeakRefVec<HTMLStreamParser>>,
    is_destroyed: Cell<bool>,
    /// Whether or not animated images need to have their contents updated.
    has_pending_animated_image_update: Cell<bool>,
    /// <https://w3c.github.io/slection-api/#dfn-selection>
    selection: MutNullableDom<Selection>,
    /// A timeline for animations which is used for synchronizing animations.
    /// <https://drafts.csswg.org/web-animations/#timeline>
    timeline: Dom<DocumentTimeline>,
    /// Animations for this Document
    animation_manager: AnimationManager,

    /// Sanderling: <https://drafts.csswg.org/css-view-transitions-1/#document-active-view-transition>
    active_view_transition: MutNullableDom<ViewTransition>,
    /// Sanderling: whether there was a `pagereveal` event since the page was last shown.
    has_been_revealed: Cell<bool>,
    /// Sanderling: whether there was a `pageswap` event since the page was last shown.
    has_told_of_next_page: Cell<bool>,
    /// Sanderling: the transitions whose functions are still to be called.
    transition_callbacks: DomRefCell<Vec<Dom<ViewTransition>>>,
    /// Pictures of a view transition that is over. They go once the page is painted without them.
    #[no_trace]
    old_transition_pictures: RefCell<Vec<ImageKey>>,
    /// The nearest inclusive ancestors to all the nodes that require a restyle.
    dirty_root: MutNullableDom<Element>,
    /// <https://html.spec.whatwg.org/multipage/#will-declaratively-refresh>
    declarative_refresh: DomRefCell<Option<DeclarativeRefresh>>,
    /// <https://drafts.csswg.org/resize-observer/#dom-document-resizeobservers-slot>
    ///
    /// Note: we are storing, but never removing, resize observers.
    /// The lifetime of resize observers is specified at
    /// <https://drafts.csswg.org/resize-observer/#lifetime>.
    /// But implementing it comes with known problems:
    /// - <https://bugzilla.mozilla.org/show_bug.cgi?id=1596992>
    /// - <https://github.com/w3c/csswg-drafts/issues/4518>
    resize_observers: DomRefCell<Vec<Dom<ResizeObserver>>>,
    /// The set of all fonts loaded by this document.
    /// <https://drafts.csswg.org/css-font-loading/#font-face-source>
    fonts: MutNullableDom<FontFaceSet>,
    /// <https://html.spec.whatwg.org/multipage/#visibility-state>
    visibility_state: Cell<DocumentVisibilityState>,
    /// Added for Sanderling: whether the tab of this document is hidden, which is the "system
    /// visibility state" of the specification.
    is_tab_hidden: Cell<bool>,
    /// <https://www.iana.org/assignments/http-status-codes/http-status-codes.xhtml>
    status_code: Option<u16>,
    /// <https://html.spec.whatwg.org/multipage/#is-initial-about:blank>
    is_initial_about_blank: Cell<bool>,
    /// <https://dom.spec.whatwg.org/#document-allow-declarative-shadow-roots>
    allow_declarative_shadow_roots: Cell<bool>,
    /// Sanderling: whether this is only there for the parser to put a fragment in.
    is_for_parsed_fragment: Cell<bool>,
    /// <https://w3c.github.io/webappsec-upgrade-insecure-requests/#insecure-requests-policy>
    #[no_trace]
    inherited_insecure_requests_policy: Cell<Option<InsecureRequestsPolicy>>,
    /// <https://w3c.github.io/webappsec-mixed-content/#categorize-settings-object>
    has_trustworthy_ancestor_origin: Cell<bool>,
    /// <https://w3c.github.io/IntersectionObserver/#document-intersectionobservertaskqueued>
    intersection_observer_task_queued: Cell<bool>,
    /// Active intersection observers that should be processed by this document in
    /// the update intersection observation steps.
    /// <https://w3c.github.io/IntersectionObserver/#run-the-update-intersection-observations-steps>
    /// > Let observer list be a list of all IntersectionObservers whose root is in the DOM tree of document.
    /// > For the top-level browsing context, this includes implicit root observers.
    ///
    /// Details of which document that should process an observers is discussed further at
    /// <https://github.com/w3c/IntersectionObserver/issues/525>.
    ///
    /// The lifetime of an intersection observer is specified at
    /// <https://github.com/w3c/IntersectionObserver/issues/525>.
    intersection_observers: DomRefCell<Vec<Dom<IntersectionObserver>>>,
    /// <https://html.spec.whatwg.org/multipage/#lazy-load-intersection-observer>
    lazy_load_intersection_observer: MutNullableDom<IntersectionObserver>,
    /// Added for Sanderling: watches which videos can be seen.
    video_intersection_observer: MutNullableDom<IntersectionObserver>,
    /// The node that is currently highlighted by the devtools
    highlighted_dom_node: MutNullableDom<Node>,
    /// Resolved LCP candidate elements, keyed by their [LCPCandidateID].
    lcp_candidates: DomRefCell<HashMapTracedValues<LCPCandidateID, LCPCandidateAndElement>>,
    /// The [`PaintTimingInfo`] for this document with [`rendering_update_end_time`] set.
    /// <https://www.w3.org/TR/paint-timing/#paint-timing-info>
    #[no_trace]
    paint_timing_info: Cell<PaintTimingInfo>,
    /// Container Timing updates awaiting a paint time, keyed by their [ContainerTimingID].
    container_timing_records:
        DomRefCell<HashMapTracedValues<ContainerTimingID, ContainerTimingRecordAndElements>>,
    /// The first time each container was painted, keyed by
    /// [`ContainerTimingRecord::root_element`]. Layout has no notion of when compositing
    /// happens, so this is remembered here, from the paint time of the first entry
    /// reported for a given container.
    /// <https://wicg.github.io/container-timing/#dom-performancecontainertiming-firstrendertime>
    #[no_trace]
    container_first_render_times: DomRefCell<HashMap<OpaqueNode, CrossProcessInstant>>,
    /// The constructed stylesheet that is adopted by this [Document].
    /// The DOM-side adopted stylesheet list for this [Document], including duplicates.
    /// <https://drafts.csswg.org/cssom/#dom-documentorshadowroot-adoptedstylesheets>
    adopted_stylesheets: DomRefCell<Vec<Dom<CSSStyleSheet>>>,
    /// Sanderling: the isolated world that each of them comes from, or 0 for the page.
    stylesheet_adopters: RefCell<Vec<usize>>,
    /// <https://drafts.csswg.org/cssom-view/#document-pending-scroll-events>
    /// > Each Document has an associated list of pending scroll events, which stores
    /// > pairs of (EventTarget, DOMString), initially empty.
    pending_scroll_events: DomRefCell<Vec<PendingScrollEvent>>,
    /// Added for Sanderling: what scrolls smoothly, or is scrolled by the user.
    ongoing_scrolls: DomRefCell<Vec<OngoingScroll>>,
    /// Added for Sanderling: the boxes that rest at a snap position.
    snapped_boxes: DomRefCell<Vec<SnappedBox>>,
    /// Added for Sanderling: those that have to be snapped for the first time.
    new_snap_containers: DomRefCell<Vec<Dom<EventTarget>>>,
    /// Added for Sanderling: whether there was a layout since these were last looked at.
    layout_moved_snapped_boxes: Cell<bool>,
    /// Added for Sanderling: the promises for smooth scrolls that go on, and the boxes that the
    /// method that runs has started to scroll, if it returns such a promise.
    awaited_scrolls: DomRefCell<Vec<AwaitedScrolls>>,
    started_scrolls: DomRefCell<Option<Vec<Dom<EventTarget>>>>,
    /// Other reasons that a rendering update might be required for this [`Document`].
    rendering_update_reasons: Cell<RenderingUpdateReason>,
    /// Whether or not this [`Document`] is waiting on canvas image updates. If it is
    /// waiting it will not do any new layout until the canvas images are up-to-date in
    /// the renderer.
    waiting_on_canvas_image_updates: Cell<bool>,
    /// Whether we have already noted that the document element was removed.
    root_removal_noted: Cell<bool>,
    /// The current rendering epoch, which is used to track updates in the renderer.
    ///
    ///   - Every display list update also advances the Epoch, so that the renderer knows
    ///     when a particular display list is ready in order to take a screenshot.
    ///   - Canvas image updates happen asynchronously and are tagged with this Epoch. Until
    ///     those asynchronous updates are complete, the `Document` will not perform any
    ///     more rendering updates.
    #[no_trace]
    current_rendering_epoch: Cell<Epoch>,
    /// The global custom element reaction stack for this script thread.
    #[conditional_malloc_size_of]
    custom_element_reaction_stack: Rc<CustomElementReactionStack>,
    #[no_trace]
    /// <https://html.spec.whatwg.org/multipage/#active-sandboxing-flag-set>,
    active_sandboxing_flag_set: Cell<SandboxingFlagSet>,
    #[no_trace]
    /// The [`SandboxingFlagSet`] use to create the browsing context for this [`Document`].
    /// These are cached here as they cannot always be retrieved readily if the owner of
    /// browsing context (either `<iframe>` or popup) might be in a different `ScriptThread`.
    ///
    /// See
    /// <https://html.spec.whatwg.org/multipage/#determining-the-creation-sandboxing-flags>.
    creation_sandboxing_flag_set: Cell<SandboxingFlagSet>,
    /// Sanderling: files with icons that inline SVGs refer to.
    #[no_trace]
    #[ignore_malloc_size_of = "Defined in sprite.rs"]
    sprite_files: SpriteFiles,
    /// The cached favicon for that document.
    #[no_trace]
    favicon: RefCell<Option<Image>>,
    /// Whether an explicit `<link rel="icon">` was ever found in this [`Document`].
    ever_had_favicon_link: Cell<bool>,

    /// All websockets created that are associated with this document.
    websockets: DOMTracker<WebSocket>,

    /// Added for Sanderling: for [`Self::plays_sound`].
    audio_contexts: DOMTracker<AudioContext>,

    /// <https://html.spec.whatwg.org/multipage/#playing-the-media-resource>
    /// Active media elements that are kept alive while playing or eligible for autoplay.
    active_media_elements: DomRefCell<FxHashSet<Dom<HTMLMediaElement>>>,
    /// Added for Sanderling: what scripts hold so that the screen stays on.
    wake_locks: DomRefCell<Vec<Dom<WakeLockSentinel>>>,
    /// Added for Sanderling: the browser has heard that the screen has to stay on.
    keeps_screen_on: Cell<bool>,

    /// Added for Sanderling: they load once the page is shown for the first time.
    waiting_media_elements: DomRefCell<FxHashSet<Dom<HTMLMediaElement>>>,

    /// <https://html.spec.whatwg.org/multipage/#details-name-group>
    details_name_groups: DomRefCell<Option<DetailsNameGroups>>,

    /// <https://html.spec.whatwg.org/multipage/#registerprotocolhandler()-automation-mode>
    #[no_trace]
    protocol_handler_automation_mode: RefCell<CustomHandlersAutomationMode>,

    /// Reflect the value of that preferences to prevent paying the cost of a RwLock access.
    layout_animations_test_enabled: bool,

    /// <https://w3c.github.io/editing/docs/execCommand/#state-override>
    #[no_trace]
    state_override: DomRefCell<FxHashMap<CommandName, bool>>,

    /// <https://w3c.github.io/editing/docs/execCommand/#value-override>
    #[no_trace]
    value_override: DomRefCell<FxHashMap<CommandName, DOMString>>,

    /// Sanderling: Whether the text that was typed last is at the end of a link and belongs to it,
    /// as it replaced text of the link. What is typed next does then too.
    typing_in_link: Cell<bool>,
    /// <https://html.spec.whatwg.org/multipage/#design-mode-enabled>
    design_mode_enabled: Cell<bool>,

    /// Sanderling: Whether the command that runs comes from a person and not from a script.
    is_person_typing: Cell<bool>,

    /// <https://w3c.github.io/editing/docs/execCommand/#default-single-line-container-name>
    #[no_trace]
    default_single_line_container_name: Cell<DefaultSingleLineContainerName>,

    /// <https://w3c.github.io/editing/docs/execCommand/#css-styling-flag>
    css_styling_flag: Cell<bool>,

    /// Sanderling: What can be undone in elements with `contenteditable`.
    edit_history: DomRefCell<EditHistory>,

    /// Sanderling: The misspelled words in what the user writes.
    spelling: Spelling,

    /// Sanderling: The text that an input method is working on in such an element.
    composition: DomRefCell<Option<Composition>>,

    /// Sanderling: See [`Column`].
    caret_column: DomRefCell<Option<Column>>,

    /// Data necessary for maintaining the accessibility tree.
    accessibility_data: DomRefCell<AccessibilityData>,

    /// <https://html.spec.whatwg.org/multipage/#iframe-load-in-progress>
    iframe_load_in_progress: Cell<bool>,
    /// <https://html.spec.whatwg.org/multipage/#mute-iframe-load>
    mute_iframe_load: Cell<bool>,

    /// The mechanism by which time-outs and intervals are scheduled.
    /// <https://html.spec.whatwg.org/multipage/#timers>
    timers: OneshotTimers,

    #[no_trace]
    pipeline_id: PipelineId,

    /// A [`TaskManager`] for this [`Window`].
    #[conditional_malloc_size_of]
    task_manager: Rc<TaskManager>,

    #[ignore_malloc_size_of = "ImageCache"]
    #[no_trace]
    image_cache: StdArc<dyn ImageCache>,

    /// <https://html.spec.whatwg.org/multipage/#doc-history>
    history: MutNullableDom<History>,

    /// A theme override provided by devtools.
    #[no_trace]
    theme_override: Cell<Option<Theme>>,

    /// Language specific for this document, set by a meta element
    #[no_trace]
    default_language: AtomicRefCell<Option<String>>,

    /// True if this document is no longer the active document of its associated
    /// window.
    window_detached: Cell<bool>,

    /// <https://html.spec.whatwg.org/multipage/#concept-document-ancestor-origins-list>
    ancestor_origins_list: MutNullableDom<DOMStringList>,

    /// <https://html.spec.whatwg.org/multipage/#concept-document-internal-ancestor-origin-objects-list>
    #[no_trace]
    internal_ancestor_origin_objects_list: RefCell<Option<Vec<ImmutableOrigin>>>,
    /// Added for Sanderling: where the page around this one is, if this is in a frame.
    #[no_trace]
    parent_place: RefCell<Option<FramePlace>>,
    /// Added for Sanderling: whether the page sends Global Privacy Control.
    privacy_control: Cell<bool>,
    /// Added for Sanderling: what the pages around this one allow, if there are any, and its header.
    #[no_trace]
    frame_features: RefCell<Option<FrameFeatures>>,
    #[no_trace]
    declared_features: RefCell<DeclaredFeatures>,
    /// Added for Sanderling: how many bytes the page around this one leaves to `fetchLater` here.
    reserved_deferred_fetch: Cell<u32>,
    /// Added for Sanderling: whether the browser knows that the page has asked for a key system, and
    /// that it has a film that needs one.
    has_asked_for_keys: Cell<bool>,
    has_protected_film: Cell<bool>,
    /// Added for Sanderling: whether the user has typed or chosen something here.
    is_edited: Cell<bool>,
    /// Added for Sanderling: how far to scroll once it is loaded, if the user has come back to it.
    scroll_to: Cell<Option<(f32, f32)>>,
    /// Added for Sanderling.
    #[no_trace]
    fragment_scroll: Cell<FragmentScroll>,

    /// A vector of weak references to Range instances that are live on
    /// this document.
    live_ranges: WeakRangeVec,

    /// Sanderling: the node iterators whose root was in this document when they were created.
    node_iterators: DOMTracker<NodeIterator>,

    /// module map is used when importing JavaScript modules
    /// <https://html.spec.whatwg.org/multipage/#concept-settings-object-module-map>
    #[ignore_malloc_size_of = "mozjs"]
    module_map: DomRefCell<HashMapTracedValues<ModuleRequest, ModuleStatus>>,
}

/// <https://fetch.spec.whatwg.org/#reserved-deferred-fetch-quota-minimal-quota>
const MINIMAL_DEFERRED_FETCH_QUOTA: u32 = 8 * 1024;
/// <https://fetch.spec.whatwg.org/#reserved-deferred-fetch-quota-normal-quota>
const NORMAL_DEFERRED_FETCH_QUOTA: u32 = 64 * 1024;
/// <https://fetch.spec.whatwg.org/#quota-reserved-for-deferred-fetch-minimal>
const RESERVED_FOR_MINIMAL_DEFERRED_FETCH: u32 = 128 * 1024;

impl Document {
    pub(crate) fn module_map(
        &self,
    ) -> &DomRefCell<HashMapTracedValues<ModuleRequest, ModuleStatus>> {
        &self.module_map
    }

    pub(crate) fn history(&self, cx: &mut JSContext) -> DomRoot<History> {
        self.history.or_init(|| History::new(cx, &self.window))
    }

    pub(crate) fn image_cache(&self) -> StdArc<dyn ImageCache> {
        self.image_cache.clone()
    }

    pub(crate) fn task_manager(&self) -> Rc<TaskManager> {
        self.task_manager.clone()
    }

    pub(crate) fn timers(&self) -> &OneshotTimers {
        &self.timers
    }

    pub(crate) fn pipeline_id(&self) -> PipelineId {
        self.pipeline_id
    }

    /// <https://html.spec.whatwg.org/multipage/#unloading-document-cleanup-steps>
    fn unloading_cleanup_steps(&self, cx: &mut JSContext) {
        // > https://fullscreen.spec.whatwg.org/#model
        // > "Whenever the unloading document cleanup steps run with a document, fully exit fullscreen document."
        self.overlay_handler().fully_exit_fullscreen(cx);

        // Step 1. Let window be document's relevant global object.
        // Step 2. For each WebSocket object webSocket whose relevant global object is window, make disappear webSocket.
        if self.close_outstanding_websockets() {
            // If this affected any WebSocket objects, then make document unsalvageable given document and "websocket".
            self.salvageable.set(false);
        }

        // Sanderling: another page waits for this one to close a database.
        if self
            .window
            .as_global_scope()
            .indexeddb_factory()
            .is_some_and(|factory| factory.is_in_the_way())
        {
            self.salvageable.set(false);
        }

        // Sanderling: a page that is only kept for going back must not keep others waiting.
        if self.window.as_global_scope().give_locks_back() {
            self.salvageable.set(false);
        }

        // Sanderling: cameras, microphones and calls end with their page.
        if self.window.stop_streams() {
            self.salvageable.set(false);
        }

        self.clean_up_media_elements(cx.no_gc());

        // Step 3. For each WebTransport object transport whose relevant global object is window, run the context cleanup steps given transport.
        // TODO

        // Step 4. If document's salvageable state is false, then:
        if !self.salvageable.get() && !self.window_detached() {
            let global_scope = self.window.as_global_scope();

            // Step 4.1. For each EventSource object eventSource whose relevant global object is equal to window, forcibly close eventSource.
            global_scope.close_event_sources();

            // Step 4.2. Clear window's map of active timers.
            self.timers.clear();

            // Ensure the constellation discards all bfcache information for this document.
            let msg = ScriptToConstellationMessage::DiscardDocument;
            let _ = global_scope.script_to_constellation_chan().send(msg);
        }

        // If any element has requested to open a control, we should hide all of them
        self.embedder_controls().hide_all_embedder_controls();
    }

    /// Sanderling: gives this page up if it is only kept for going back.
    pub(crate) fn discard_if_left(&self) {
        if self.is_fully_active() || !self.salvageable.get() || self.window_detached() {
            return;
        }
        self.salvageable.set(false);
        let _ = self
            .window
            .as_global_scope()
            .script_to_constellation_chan()
            .send(ScriptToConstellationMessage::DiscardDocument);
    }

    pub(crate) fn track_websocket(&self, websocket: &WebSocket) {
        self.websockets.track(websocket);
    }

    fn close_outstanding_websockets(&self) -> bool {
        let mut closed_any_websocket = false;
        self.websockets.for_each(|websocket: DomRoot<WebSocket>| {
            if websocket.make_disappear() {
                closed_any_websocket = true;
            }
        });
        closed_any_websocket
    }

    pub(crate) fn hold_wake_lock(&self, lock: &WakeLockSentinel) {
        self.wake_locks.borrow_mut().push(Dom::from_ref(lock));
        self.update_screen();
    }

    pub(crate) fn forget_wake_lock(&self, lock: &WakeLockSentinel) {
        self.wake_locks.borrow_mut().retain(|it| &**it != lock);
        self.update_screen();
    }

    /// Added for Sanderling: the screen stays on while a page that can be seen wants that, or
    /// shows a film or somebody in a call.
    pub(crate) fn update_screen(&self) {
        let is_kept = !self.Hidden() &&
            (!self.wake_locks.borrow().is_empty() ||
                (self.active_media_elements.borrow().iter()).any(|it| it.keeps_screen_on()));
        if self.keeps_screen_on.replace(is_kept) != is_kept {
            self.window.send_to_constellation(ScriptToConstellationMessage::KeepScreenOn(is_kept));
        }
    }

    pub(crate) fn register_active_media_element(&self, element: &HTMLMediaElement) {
        self.active_media_elements
            .borrow_mut()
            .insert(Dom::from_ref(element));
    }

    pub(crate) fn unregister_active_media_element(&self, element: &HTMLMediaElement) {
        self.active_media_elements
            .borrow_mut()
            .remove(&Dom::from_ref(element));
    }

    /// Added for Sanderling.
    pub(crate) fn track_audio_context(&self, context: &AudioContext) {
        self.audio_contexts.track(context);
    }

    /// Added for Sanderling: whether something is playing that may be heard. What an `AudioContext`
    /// plays is not known, so each one that runs counts.
    pub(crate) fn plays_sound(&self) -> bool {
        let mut is_audio_running = false;
        self.audio_contexts
            .for_each(|context| is_audio_running |= context.base().is_running());
        is_audio_running ||
            self.active_media_elements
                .borrow()
                .iter()
                .any(|element| element.may_be_heard())
    }

    /// Added for Sanderling.
    pub(crate) fn wait_to_load_media(&self, element: &HTMLMediaElement) {
        self.waiting_media_elements
            .borrow_mut()
            .insert(Dom::from_ref(element));
    }

    /// Added for Sanderling.
    pub(crate) fn load_waiting_media(&self) {
        let elements: Vec<DomRoot<HTMLMediaElement>> = self
            .waiting_media_elements
            .borrow()
            .iter()
            .map(|element| DomRoot::from_ref(&**element))
            .collect();
        self.waiting_media_elements.borrow_mut().clear();
        for element in &elements {
            element.load_now_that_it_is_shown();
        }
    }

    /// Sanderling: the one that plays in a small window.
    pub(crate) fn small_window_video(&self) -> Option<DomRoot<HTMLVideoElement>> {
        self.small_window_video.get()
    }

    pub(crate) fn set_small_window_video(&self, video: Option<&HTMLVideoElement>) {
        self.small_window_video.set(video);
    }

    fn clean_up_media_elements(&self, no_gc: &NoGC) {
        if let Some(video) = self.small_window_video() {
            video.close_small_window();
        }
        self.waiting_media_elements.borrow_mut().clear();
        let media_elements: Vec<DomRoot<HTMLMediaElement>> = self
            .active_media_elements
            .borrow()
            .iter()
            .map(|e| DomRoot::from_ref(&**e))
            .collect();
        self.active_media_elements.borrow_mut().clear();
        for element in &media_elements {
            element.clean_up_on_document_unload(self, no_gc);
        }
    }

    fn document_element_changed(&self) {
        if self.GetDocumentElement().is_some() {
            // The document element was inserted or replaced. Schedule a restyle so
            // that the new contents are rendered.
            self.add_restyle_reason(RestyleReason::DOMChanged);
            // This ensures that if the document element is removed in the future, it
            // will trigger a new empty display list.
            self.root_removal_noted.set(false);
        } else if !self.root_removal_noted.get() {
            // If there is no document element, attempt to trigger a new root removal update,
            // but do not do any updating of the dirty root or HAS_DIRTY_DESCENDANTS flags.
            self.add_restyle_reason(RestyleReason::DOMChanged);
            self.root_removal_noted.set(true);
        }
    }

    /// This is a port of Gecko's restyle root architecture. The idea is that we track a
    /// node which is the root of restyle damage. Below that root, certain nodes can be
    /// marked with a HAS_DIRTY_DESCENDANTS flag which means they should be traversed
    /// during styling and damage propagation. Above the dirty root nothing should be
    /// marked with the HAS_DIRTY_DESCENDANTS flag.
    ///
    /// The overall algorithm is as follows:
    /// * When the first dirty element is noted, we just set it as the restyle root.
    /// * When additional dirty elements are noted, we propagate the given bit up
    ///   the tree, until we either reach the dirty root or the document root.
    /// * If we reach the document root, we then propagate the HAS_DIRTY_DESCENDANTS
    ///   flags up the tree until we cross the path of the new root. Once
    ///   we find this common ancestor, we record it as the restyle root, and then
    ///   clear the bits between the new restyle root and the document root.
    pub(crate) fn note_dirty_element(&self, no_gc: &NoGC, element: &Element) {
        let node = element.upcast::<Node>();

        debug_assert!(*node.owner_doc() == *self);
        if !node.is_connected() {
            return;
        }

        let parent_element = match node.parent_in_flat_tree(no_gc) {
            FlatTreeParent::Parent(parent) => UnrootedDom::downcast::<Element>(parent),
            FlatTreeParent::NotInFlatTree | FlatTreeParent::RootNode => return,
        };

        // The node may not have a parent element if it is a direct descendant of the
        // `Document` node (i.e. it is the document element aka the `<html>` element in HTML
        // documents).
        if let Some(parent_element) = parent_element {
            // If the parent isn't styled, then it either isn't part of the flat tree or will
            // be styled later, ensuring the layout of the dirtied node as well.
            if !parent_element.is_styled() {
                return;
            }
            // If the parent has `display: none`, the change that caused the node to be dirty
            // will not affect style or layout.
            if parent_element.is_display_none() {
                return;
            }
        }

        let Some(old_dirty_root) = self.dirty_root.get() else {
            node.set_flag(NodeFlags::HAS_DIRTY_DESCENDANTS, true);
            self.set_dirty_root(no_gc, Some(element));
            return;
        };

        let old_dirty_root_node = old_dirty_root.upcast::<Node>();
        for ancestor in element
            .upcast::<Node>()
            .inclusive_ancestors_in_flat_tree_unrooted(no_gc)
        {
            // Never mark the Document node as having dirty descendants. It's never the dirty root.
            if !ancestor.is::<Element>() {
                break;
            }

            if ancestor.get_flag(NodeFlags::HAS_DIRTY_DESCENDANTS) {
                return;
            }

            ancestor.set_flag(NodeFlags::HAS_DIRTY_DESCENDANTS, true);

            // If this node is already under the existing dirty root, there is nothing else to
            // do apart from marking this node as having dirty descendants. We need to ensure
            // we mark the root as having dirty descendants now because that has become true.
            if old_dirty_root_node == &**ancestor {
                return;
            }
        }

        let common_element_ancestor = old_dirty_root_node
            .inclusive_ancestors_in_flat_tree_unrooted(no_gc)
            .skip(1) // Skip the old root itself.
            .find_map(|ancestor| {
                // Never mark the Document node as having dirty descendants. It's never the dirty root.
                let element = ancestor.downcast::<Element>().map(DomRoot::from_ref)?;
                if ancestor.get_flag(NodeFlags::HAS_DIRTY_DESCENDANTS) {
                    return Some(element);
                }
                ancestor.set_flag(NodeFlags::HAS_DIRTY_DESCENDANTS, true);
                None
            });

        // In the case that there was no common ancestor dirty root, one or both of the nodes
        // is not in the flat tree any longer. When this happens just move the dirty root to
        // the document element.
        let Some(new_dirty_root) = common_element_ancestor else {
            let new_dirty_root = self.GetDocumentElement();
            if let Some(new_dirty_root) = new_dirty_root.as_ref() {
                new_dirty_root
                    .upcast::<Node>()
                    .set_flag(NodeFlags::HAS_DIRTY_DESCENDANTS, true);
            }
            self.set_dirty_root(no_gc, new_dirty_root.as_deref());
            return;
        };

        // Now mark all nodes *above* the new dirty root as not having dirty descendants
        // to ensure our invariant that nothing above the dirty root is marked with this
        // flag.
        for ancestor in new_dirty_root
            .upcast::<Node>()
            .inclusive_ancestors_in_flat_tree_unrooted(no_gc)
            .skip(1)
        {
            ancestor.set_flag(NodeFlags::HAS_DIRTY_DESCENDANTS, false)
        }

        self.set_dirty_root(no_gc, Some(&*new_dirty_root));
    }

    fn set_dirty_root(&self, no_gc: &NoGC, new_dirty_root: Option<&Element>) {
        // Assertion: No nodes above the dirty root should be marked with the HAS_DIRTY_DESCENDANTS flag.
        debug_assert!(new_dirty_root.as_ref().is_none_or(|new_dirty_root| {
            new_dirty_root
                .upcast::<Node>()
                .inclusive_ancestors_in_flat_tree_unrooted(no_gc)
                .skip(1)
                .all(|node| !node.get_flag(NodeFlags::HAS_DIRTY_DESCENDANTS))
        }));
        self.dirty_root.set(new_dirty_root);
    }

    /// Sanderling: notes that children of `parent` were added or removed, if a `:has()` or a
    /// selector such as `:nth-child()`, which may be in one, has looked there.
    pub(crate) fn note_children_changed_for_has_selectors(
        &self,
        no_gc: &NoGC,
        parent: &Node,
        mutation: &ChildrenMutation,
    ) {
        if !parent.is_connected() {
            return;
        }
        let was_searched = |element: Option<DomRoot<Element>>, flags: ElementSelectorFlags| {
            element.is_some_and(|element| element.get_selector_flags().intersects(flags))
        };
        let siblings = ElementSelectorFlags::RELATIVE_SELECTOR_SEARCH_DIRECTION_SIBLING;
        if was_searched(
            parent.downcast::<Element>().map(DomRoot::from_ref),
            ElementSelectorFlags::RELATIVE_SELECTOR_SEARCH_DIRECTION_ANCESTOR |
                ElementSelectorFlags::HAS_EMPTY_SELECTOR |
                ElementSelectorFlags::HAS_SLOW_SELECTOR |
                ElementSelectorFlags::HAS_SLOW_SELECTOR_LATER_SIBLINGS |
                ElementSelectorFlags::HAS_EDGE_CHILD_SELECTOR,
        ) || mutation.previous_child().is_some_and(|previous| {
            was_searched(
                previous
                    .inclusively_preceding_siblings_unrooted(no_gc)
                    .map(|node| node.as_rooted())
                    .find_map(DomRoot::downcast::<Element>),
                siblings,
            )
        }) {
            self.parents_changed_for_has_selectors
                .borrow_mut()
                .insert(Dom::from_ref(parent));
        }
    }

    /// Sanderling: marks the elements whose style may change because of a `:has()` when `node` is
    /// removed from its parent or moved away. It has to be called right before.
    pub(crate) fn invalidate_has_selectors_before_removal(&self, no_gc: &NoGC, node: &Node) {
        if !node.is::<Element>() || !node.is_connected() {
            return;
        }
        // Whether a `:has()` has come past here. It may also have stopped before the node, at
        // another one that it was looking for.
        let was_searched = |element: Option<DomRoot<Element>>, flags: ElementSelectorFlags| {
            element.is_some_and(|element| element.get_selector_flags().intersects(flags))
        };
        if !was_searched(
            node.GetParentElement(),
            ElementSelectorFlags::RELATIVE_SELECTOR_SEARCH_DIRECTION_ANCESTOR,
        ) && !was_searched(
            node.preceding_siblings()
                .find_map(DomRoot::downcast::<Element>),
            ElementSelectorFlags::RELATIVE_SELECTOR_SEARCH_DIRECTION_SIBLING,
        ) {
            return;
        }

        let changes = {
            let mut pending = self.pending_restyles.borrow_mut();
            if pending.is_empty() {
                Vec::new()
            } else {
                node.traverse_preorder_unrooted(no_gc, ShadowIncluding::No)
                    .filter_map(|node| {
                        let restyle =
                            pending.remove(&Dom::from_ref(node.downcast::<Element>()?))?;
                        Some((node.to_trusted_node_address(), restyle.0))
                    })
                    .collect()
            }
        };
        if !self
            .window
            .layout()
            .invalidate_has_selectors_before_removal(node.to_trusted_node_address(), changes)
        {
            return;
        }

        // The elements may be anywhere, and those above them are marked already.
        let Some(root) = self.GetDocumentElement() else {
            return;
        };
        if let Some(old_root) = self.dirty_root.get() {
            for ancestor in old_root
                .upcast::<Node>()
                .inclusive_ancestors_in_flat_tree_unrooted(no_gc)
                .take_while(|ancestor| ancestor.is::<Element>())
            {
                ancestor.set_flag(NodeFlags::HAS_DIRTY_DESCENDANTS, true);
            }
        }
        root.upcast::<Node>()
            .set_flag(NodeFlags::HAS_DIRTY_DESCENDANTS, true);
        self.set_dirty_root(no_gc, Some(&root));
    }

    /// Sanderling: notes that `node` has a new place, but keeps its style.
    pub(crate) fn note_moved_for_has_selectors(&self, node: &Node) {
        if node.is::<Element>() {
            self.nodes_moved_for_has_selectors
                .borrow_mut()
                .push(Dom::from_ref(node));
        }
    }

    /// The nodes noted by [`Self::note_children_changed_for_has_selectors`] and
    /// [`Self::note_moved_for_has_selectors`] that are still in the document.
    pub(crate) fn take_changes_for_has_selectors(
        &self,
    ) -> (Vec<TrustedNodeAddress>, Vec<TrustedNodeAddress>) {
        let address = |node: Dom<Node>| node.is_connected().then(|| node.to_trusted_node_address());
        (
            self.parents_changed_for_has_selectors
                .borrow_mut()
                .drain()
                .filter_map(address)
                .collect(),
            self.nodes_moved_for_has_selectors
                .borrow_mut()
                .drain(..)
                .filter_map(address)
                .collect(),
        )
    }

    pub(crate) fn take_dirty_root(&self) -> Option<DomRoot<Element>> {
        self.dirty_root.take()
    }

    #[inline]
    pub(crate) fn loader(&self) -> Ref<'_, DocumentLoader> {
        self.loader.borrow()
    }

    #[inline]
    pub(crate) fn loader_mut(&self) -> RefMut<'_, DocumentLoader> {
        self.loader.borrow_mut()
    }

    #[inline]
    pub(crate) fn has_browsing_context(&self) -> bool {
        self.has_browsing_context
    }

    /// <https://html.spec.whatwg.org/multipage/#concept-document-bc>
    #[inline]
    pub(crate) fn browsing_context(&self) -> Option<DomRoot<WindowProxy>> {
        if self.has_browsing_context {
            self.window.undiscarded_window_proxy()
        } else {
            None
        }
    }

    pub(crate) fn webview_id(&self) -> WebViewId {
        self.window.webview_id()
    }

    #[inline]
    pub(crate) fn window(&self) -> &Window {
        &self.window
    }

    #[inline]
    pub(crate) fn is_html_document(&self) -> bool {
        self.is_html_document
    }

    pub(crate) fn is_xhtml_document(&self) -> bool {
        self.content_type.matches(APPLICATION, "xhtml+xml")
    }

    /// <https://html.spec.whatwg.org/multipage/#fully-active>
    pub(crate) fn is_fully_active(&self) -> bool {
        // > A Document d is said to be fully active when d is the active document of a
        // > navigable navigable, and either navigable is a top-level traversable or
        // > navigable's container document is fully active.
        self.is_active() &&
            (self.window.is_top_level() || self.activity.get() == DocumentActivity::FullyActive)
    }

    /// <https://html.spec.whatwg.org/multipage/#nav-document>
    pub(crate) fn is_active(&self) -> bool {
        // > A navigable's active document is its active session history entry's document.
        //
        // The first two checks stand in for when the document is not the active session history
        // entry's document, as when that happens they will be false. The session history entry
        // is not really implemented in script in the same way the specification says.
        self.browsing_context().is_some() &&
            !self.window_detached() &&
            self.activity.get() != DocumentActivity::Inactive
    }

    #[inline]
    pub(crate) fn current_rendering_epoch(&self) -> Epoch {
        self.current_rendering_epoch.get()
    }

    /// Get the [`Selection`] instance for this [`Document`] if there is one or `None`.
    #[inline]
    pub(crate) fn selection(&self) -> Option<DomRoot<Selection>> {
        self.selection.get()
    }

    pub(crate) fn set_activity(&self, cx: &mut JSContext, activity: DocumentActivity) {
        // This function should only be called on documents with a browsing context
        assert!(self.has_browsing_context);
        if activity == self.activity.get() {
            return;
        }

        // Set the document's activity level, reflow if necessary, and suspend or resume timers.
        self.activity.set(activity);
        // Also one that stands still in the small window.
        let videos: Vec<DomRoot<HTMLVideoElement>> = self
            .active_media_elements
            .borrow()
            .iter()
            .filter_map(|media| media.downcast().map(DomRoot::from_ref))
            .chain(self.small_window_video())
            .collect();
        for video in videos {
            video.document_activity_changed();
        }
        let media = ServoMedia::get();
        let pipeline_id = self.window().pipeline_id();
        let client_context_id =
            sanderling_media::context_of(pipeline_id);

        if activity != DocumentActivity::FullyActive {
            if !self.window_detached() {
                self.window().suspend(cx);
                self.window().tell_host_of_absence();
            }
            self.event_handler()
                .clear_pending_events_and_notify_embedder(cx.no_gc());
            media.suspend(&client_context_id);
            return;
        }

        if self.window_detached() {
            return;
        }

        if let Some(navigation) = self.window().existing_navigation() {
            navigation.note_activation();
        }
        self.title_changed();
        self.notify_embedder_favicon();
        self.dirty_all_nodes(cx.no_gc());
        self.window().resume(cx);
        media.resume(&client_context_id);

        if self.ready_state.get() != DocumentReadyState::Complete {
            return;
        }

        // Added for Sanderling: who goes back from a page that is still loading would otherwise
        // see this one load forever, because that page does not go on.
        if self.window().is_top_level() && !self.is_initial_about_blank() {
            self.send_to_embedder(EmbedderMsg::NotifyLoadStatusChanged(
                self.webview_id(),
                LoadStatus::Complete,
            ));
        }

        // This step used to be Step 4.6 in html.spec.whatwg.org/multipage/#history-traversal
        // But it's now Step 4 in https://html.spec.whatwg.org/multipage/#reactivate-a-document
        // TODO: See #32687 for more information.
        let document = Trusted::new(self);
        self.owner_global()
            .task_manager()
            .dom_manipulation_task_source()
            .queue(task!(fire_pageshow_event: move |cx| {
                let document = document.root();
                let window = document.window();
                // Step 4.6.1
                if document.page_showing.get() {
                    // Sanderling: the tab may have changed while the document was not active.
                    document.follow_tab_visibility(cx);
                    return;
                }
                // Step 4.6.2 Set document's page showing flag to true.
                document.page_showing.set(true);
                document.has_been_revealed.set(false);
                document.has_told_of_next_page.set(false);
                document.add_rendering_update_reason(RenderingUpdateReason::ViewTransition);
                // Step 4.6.3 Update the visibility state of document to "visible".
                // Sanderling: or to that of the tab, which may be in the back.
                document.follow_tab_visibility(cx);
                // Step 4.6.4 Fire a page transition event named pageshow at document's relevant
                // global object with true.
                let event = PageTransitionEvent::new(
                    cx,
                    window,
                    atom!("pageshow"),
                    true, // bubbles
                    true, // cancelable
                    true, // persisted
                );
                let event = event.upcast::<Event>();
                event.set_trusted(true);
                window.dispatch_event_with_target_override(cx, event);
            }))
    }

    pub(crate) fn origin(&self) -> Ref<'_, MutableOrigin> {
        self.origin.borrow()
    }

    /// <https://www.w3.org/TR/paint-timing/#paint-timing-eligible>
    pub(crate) fn paint_timing_eligible(&self) -> bool {
        // A browsing context ctx is paint-timing eligible when one of the
        // following apply:
        // > ctx is a top-level browsing context.
        if self.window().is_top_level() {
            return true;
        }
        // > ctx is a nested browsing context, and the user agent has
        // > configured ctx to report paint timing.
        if let Some(top_level_document) = self.window().top_level_document_if_local() {
            // > > a user agent may decide to disable paint-timing for
            // > > cross-origin iframes, as in some scenarios their
            // > > paint-timing might reveal information about the main frame.
            return self.origin().same_origin(&top_level_document.origin());
        };
        false
    }

    /// Part of <https://html.spec.whatwg.org/multipage/#navigate-ua-inline>
    /// TODO: Remove this when we create documents after processing headers
    pub(crate) fn mark_as_internal(&self) {
        *self.origin.borrow_mut() = MutableOrigin::new(ImmutableOrigin::new_opaque());
        self.window().update_jsprincipals_from_document(self);
    }

    pub(crate) fn set_protocol_handler_automation_mode(&self, mode: CustomHandlersAutomationMode) {
        *self.protocol_handler_automation_mode.borrow_mut() = mode;
    }

    /// <https://dom.spec.whatwg.org/#concept-document-url>
    pub(crate) fn url(&self) -> ServoUrl {
        self.url.borrow().clone()
    }

    pub(crate) fn set_url(&self, url: ServoUrl) {
        *self.url.borrow_mut() = url;
    }

    pub(crate) fn about_base_url(&self) -> Option<ServoUrl> {
        self.about_base_url.borrow().clone()
    }

    pub(crate) fn set_about_base_url(&self, about_base_url: Option<ServoUrl>) {
        *self.about_base_url.borrow_mut() = about_base_url;
    }

    /// <https://html.spec.whatwg.org/multipage/#fallback-base-url>
    pub(crate) fn fallback_base_url(&self) -> ServoUrl {
        // Step 1. If document's URL matches about:blank or matches about:srcdoc,
        // and document's about base URL is non-null, then return document's about base URL.
        let document_url = self.url();
        if (document_url.matches_about_blank() || document_url.matches_about_srcdoc()) &&
            let Some(about_base_url) = self.about_base_url()
        {
            return about_base_url;
        }

        // Step 2. Return document's URL.
        document_url
    }

    pub(crate) fn sprite_files(&self) -> &SpriteFiles {
        &self.sprite_files
    }

    /// <https://html.spec.whatwg.org/multipage/#document-base-url>
    pub(crate) fn base_url(&self) -> ServoUrl {
        match self.base_element() {
            // Step 1.
            None => self.fallback_base_url(),
            // Step 2.
            Some(base) => base.frozen_base_url(),
        }
    }

    pub(crate) fn add_restyle_reason(&self, reason: RestyleReason) {
        self.needs_restyle.set(self.needs_restyle.get() | reason)
    }

    pub(crate) fn clear_restyle_reasons(&self) {
        self.needs_restyle.set(RestyleReason::empty());
    }

    pub(crate) fn stylesheets_changed_since_last_reflow(&self) -> bool {
        self.stylesheets.borrow().has_changed()
    }

    pub(crate) fn restyle_reason(&self, no_gc: &NoGC) -> RestyleReason {
        let mut condition = self.needs_restyle.get();
        if self.stylesheets_changed_since_last_reflow() {
            condition.insert(RestyleReason::StylesheetsChanged);
        }

        // FIXME: This should check the dirty bit on the document,
        // not the document element. Needs some layout changes to make
        // that workable.
        if let Some(root) = self.get_document_element_unrooted(no_gc) &&
            root.has_dirty_descendants()
        {
            condition.insert(RestyleReason::DOMChanged);
        }

        if !self.pending_restyles.borrow().is_empty() {
            condition.insert(RestyleReason::PendingRestyles);
        }

        condition
    }

    /// Returns the first `base` element in the DOM that has an `href` attribute.
    pub(crate) fn base_element(&self) -> Option<DomRoot<HTMLBaseElement>> {
        self.base_element.get()
    }

    /// Returns the first `base` element in the DOM (doesn't need to have an `href` attribute).
    pub(crate) fn target_base_element(&self) -> Option<DomRoot<HTMLBaseElement>> {
        self.target_base_element.get()
    }

    /// Refresh the cached first base element in the DOM.
    pub(crate) fn refresh_base_element(&self, cx: &mut JSContext) {
        if let Some(base_element) = self.base_element.get() {
            base_element.clear_frozen_base_url();
        }
        let new_base_element = self
            .upcast::<Node>()
            .traverse_preorder(ShadowIncluding::No)
            .filter_map(DomRoot::downcast::<HTMLBaseElement>)
            .find(|element| {
                element
                    .upcast::<Element>()
                    .has_attribute(&local_name!("href"))
            });
        if let Some(ref new_base_element) = new_base_element {
            new_base_element.set_frozen_base_url(cx);
        }
        self.base_element.set(new_base_element.as_deref());

        let new_target_base_element = self
            .upcast::<Node>()
            .traverse_preorder(ShadowIncluding::No)
            .filter_map(DomRoot::downcast::<HTMLBaseElement>)
            .next();
        self.target_base_element
            .set(new_target_base_element.as_deref());
    }

    pub(crate) fn quirks_mode(&self) -> QuirksMode {
        self.quirks_mode.get()
    }

    pub(crate) fn set_quirks_mode(&self, new_mode: QuirksMode) {
        let old_mode = self.quirks_mode.replace(new_mode);

        // Only pass the quirks mode on to layout when we are dealing with the `Window`'s
        // main `Document`, not those created with other DOM APIs.
        if old_mode != new_mode && self.has_browsing_context() {
            self.window.layout_mut().set_quirks_mode(new_mode);
        }
    }

    pub(crate) fn encoding(&self) -> &'static Encoding {
        self.encoding.get()
    }

    pub(crate) fn set_encoding(&self, encoding: &'static Encoding) {
        self.encoding.set(encoding);
    }

    pub(crate) fn content_and_heritage_changed(&self, no_gc: &NoGC, node: &Node) {
        if node.is::<Document>() {
            self.document_element_changed();
        }

        // TODO: A change to the children of a node only affects style when dealing with
        // selectors like `:has()`, so the application of this restyle should be more
        // targeted like in Gecko.
        // See https://searchfox.org/firefox-main/rev/7d438b99e58d16388e4327f2460d14ad4c8be075/layout/style/RestyleManager.cpp#245.
        node.dirty(no_gc, NodeDamage::ContentOrHeritage);
    }

    /// Remove any existing association between the provided id and any elements in this document.
    pub(crate) fn unregister_element_id(&self, cx: &mut JSContext, id: &Atom) {
        self.id_map.remove(id);
        self.reset_form_owner_for_listeners(cx, id);
    }

    /// Associate an element present in this document with the provided id.
    pub(crate) fn register_element_id(&self, cx: &mut JSContext, element: &Element, id: &Atom) {
        self.id_map.add(id, element);
        self.reset_form_owner_for_listeners(cx, id);
    }

    /// Remove any existing association between the provided name and any elements in this document.
    pub(crate) fn unregister_element_name(&self, name: &Atom) {
        self.name_map.remove(name);
    }

    /// Associate an element present in this document with the provided name.
    pub(crate) fn register_element_name(&self, element: &Element, name: &Atom) {
        self.name_map.add(name, element);
    }

    pub(crate) fn register_form_id_listener<T: ?Sized + FormControl>(
        &self,
        id: DOMString,
        listener: &T,
    ) {
        let mut map = self.form_id_listener_map.borrow_mut();
        let listener = listener.to_element();
        let set = map.entry(Atom::from(id)).or_default();
        set.insert(Dom::from_ref(listener));
    }

    pub(crate) fn unregister_form_id_listener<T: ?Sized + FormControl>(
        &self,
        id: DOMString,
        listener: &T,
    ) {
        let mut map = self.form_id_listener_map.borrow_mut();
        if let Occupied(mut entry) = map.entry(Atom::from(id)) {
            entry
                .get_mut()
                .remove(&Dom::from_ref(listener.to_element()));
            if entry.get().is_empty() {
                entry.remove();
            }
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#find-a-potential-indicated-element>
    fn find_a_potential_indicated_element(
        &self,
        cx: &mut JSContext,
        fragment: &str,
    ) -> Option<DomRoot<Element>> {
        // Step 1. If there is an element in the document tree whose root is
        // document and that has an ID equal to fragment, then return the first such element in tree order.
        // Step 3. Return null.
        self.get_element_by_id(cx.no_gc(), &Atom::from(fragment))
            // Step 2. If there is an a element in the document tree whose root is
            // document that has a name attribute whose value is equal to fragment,
            // then return the first such element in tree order.
            .or_else(|| self.get_anchor_by_name(cx, fragment))
    }

    /// Attempt to find a named element in this page's document.
    /// <https://html.spec.whatwg.org/multipage/#the-indicated-part-of-the-document>
    fn select_indicated_part(&self, cx: &mut JSContext, fragment: &str) -> Option<DomRoot<Node>> {
        // Step 1. If document's URL does not equal url with exclude fragments set to true, then return null.
        //
        // Already handled by calling function

        // Step 2. Let fragment be url's fragment.
        //
        // Already handled by calling function

        // Step 3. If fragment is the empty string, then return the special value top of the document.
        if fragment.is_empty() {
            return Some(DomRoot::from_ref(self.upcast()));
        }
        // Step 4. Let potentialIndicatedElement be the result of finding a potential indicated element given document and fragment.
        if let Some(potential_indicated_element) =
            self.find_a_potential_indicated_element(cx, fragment)
        {
            // Step 5. If potentialIndicatedElement is not null, then return potentialIndicatedElement.
            return Some(DomRoot::upcast(potential_indicated_element));
        }
        // Step 6. Let fragmentBytes be the result of percent-decoding fragment.
        let fragment_bytes = percent_decode(fragment.as_bytes());
        // Step 7. Let decodedFragment be the result of running UTF-8 decode without BOM on fragmentBytes.
        let Ok(decoded_fragment) = fragment_bytes.decode_utf8() else {
            return None;
        };
        // Step 8. Set potentialIndicatedElement to the result of finding a potential indicated element given document and decodedFragment.
        if let Some(potential_indicated_element) =
            self.find_a_potential_indicated_element(cx, &decoded_fragment)
        {
            // Step 9. If potentialIndicatedElement is not null, then return potentialIndicatedElement.
            return Some(DomRoot::upcast(potential_indicated_element));
        }
        // Step 10. If decodedFragment is an ASCII case-insensitive match for the string top, then return the top of the document.
        if decoded_fragment.eq_ignore_ascii_case("top") {
            return Some(DomRoot::from_ref(self.upcast()));
        }
        // Step 11. Return null.
        None
    }

    /// <https://html.spec.whatwg.org/multipage/#scroll-to-the-fragment-identifier>
    pub(crate) fn scroll_to_the_fragment(&self, cx: &mut JSContext, fragment: &str) {
        self.scroll_to_the_fragment_with(cx, fragment, ScrollBehavior::Auto);
    }

    /// <https://html.spec.whatwg.org/multipage/#try-to-scroll-to-the-fragment>
    ///
    /// Sanderling: as soon as the element is there, and again while what loads moves it, until the
    /// user or a script scrolls. Servo did it once, after all pictures were there. `is_last` is for
    /// the last time, just before the `load` event.
    pub(crate) fn scroll_to_the_fragment_while_loading(&self, cx: &mut JSContext, is_last: bool) {
        let state = self.fragment_scroll.get();
        if state == FragmentScroll::Done {
            return;
        }
        let url = self.url();
        let Some(fragment) = url.fragment() else {
            if is_last {
                self.fragment_scroll.set(FragmentScroll::Done);
            }
            return;
        };
        if is_last {
            self.fragment_scroll.set(FragmentScroll::Done);
        }
        // Where the user has left the page is more.
        if self.scroll_to.get().is_some() {
            return;
        }
        let part = self.select_indicated_part(cx, fragment);
        if part.is_none() && !is_last {
            return;
        }
        let window = DomRoot::from_ref(self.window());
        let now = window.scroll_offset(cx);
        match state {
            FragmentScroll::Waiting if now == Default::default() => {
                self.scroll_to_the_fragment_with(cx, fragment, ScrollBehavior::Instant);
            },
            FragmentScroll::At(x, y) if (now.x, now.y) == (x, y) => {
                if let Some(target) = part.as_deref().and_then(|part| part.downcast::<Element>()) {
                    Self::scroll_to_start_of(cx, target, ScrollBehavior::Instant);
                }
            },
            _ => {
                let target = part.as_deref().and_then(|part| part.downcast::<Element>());
                self.set_target_element(cx.no_gc(), target);
                self.fragment_scroll.set(FragmentScroll::Done);
                return;
            },
        }
        if !is_last {
            let now = window.scroll_offset(cx);
            self.fragment_scroll.set(FragmentScroll::At(now.x, now.y));
        }
    }

    fn scroll_to_start_of(cx: &mut JSContext, target: &Element, behavior: ScrollBehavior) {
        target.scroll_into_view_with_options(
            cx,
            behavior,
            ScrollAxisState::new_always_scroll_position(ScrollLogicalPosition::Start),
            ScrollAxisState::new_always_scroll_position(ScrollLogicalPosition::Nearest),
            None,
            None,
        );
    }

    fn scroll_to_the_fragment_with(
        &self,
        cx: &mut JSContext,
        fragment: &str,
        behavior: ScrollBehavior,
    ) {
        // Step 1. If document's indicated part is null, then set document's target element to null.
        //
        // > For an HTML document document, its indicated part is the result of
        // > selecting the indicated part given document and document's URL.
        let Some(indicated_part) = self.select_indicated_part(cx, fragment) else {
            self.set_target_element(cx.no_gc(), None);
            return;
        };
        // Step 2. Otherwise, if document's indicated part is top of the document, then:
        if *indicated_part == *self.upcast() {
            // Step 2.1. Set document's target element to null.
            self.set_target_element(cx.no_gc(), None);
            // Step 2.2. Scroll to the beginning of the document for document. [CSSOMVIEW]
            //
            // FIXME(stshine): this should be the origin of the stacking context space,
            // which may differ under the influence of writing mode.
            self.window.scroll(cx, 0.0, 0.0, ScrollBehavior::Instant);
            // Step 2.3. Return.
            return;
        }
        // Step 3. Otherwise:
        // Step 3.2. Let target be document's indicated part.
        let Some(target) = indicated_part.downcast::<Element>() else {
            // Step 3.1. Assert: document's indicated part is an element.
            unreachable!("Indicated part should always be an element");
        };
        // Step 3.3. Set document's target element to target.
        self.set_target_element(cx.no_gc(), Some(target));
        // Step 3.4. Run the ancestor revealing algorithm on target.
        Self::reveal_ancestors(cx, target.upcast());
        // Step 3.5. Scroll target into view, with behavior set to "auto", block set to "start", and inline set to "nearest". [CSSOMVIEW]
        Self::scroll_to_start_of(cx, target, behavior);

        // Step 3.6. Run the focusing steps for target, with the Document's viewport as the fallback
        // target.
        indicated_part.run_the_focusing_steps(
            cx,
            Some(FocusableArea::Viewport),
            FocusTrigger::Script,
        );

        // Step 3.7. Move the sequential focus navigation starting point to target.
        self.focus_handler()
            .set_sequential_focus_navigation_starting_point(target.upcast());
    }

    /// <https://html.spec.whatwg.org/multipage/#ancestor-revealing-algorithm>
    fn reveal_ancestors(cx: &mut JSContext, target: &Node) {
        let path: Vec<DomRoot<Node>> = target
            .inclusive_ancestors_in_flat_tree_unrooted(cx.no_gc())
            .map(|node| DomRoot::from_ref(&**node))
            .collect();
        let is_until_found = |element: &Element| {
            element
                .get_string_attribute(&local_name!("hidden"))
                .str()
                .eq_ignore_ascii_case("until-found")
        };

        for node in &path {
            let Some(element) = node.downcast::<Element>() else {
                continue;
            };
            if is_until_found(element) {
                node.upcast::<EventTarget>()
                    .fire_bubbling_event(cx, Atom::from("beforematch"));
                if !node.is_connected() || !is_until_found(element) {
                    return;
                }
                element.remove_attribute_by_name(cx, &local_name!("hidden"));
            }
            if let Some(details) = node.downcast::<HTMLDetailsElement>() {
                // The summary can be seen in any case.
                let is_in_summary = details
                    .find_corresponding_summary_element()
                    .is_some_and(|summary| path.iter().any(|node| **node == *summary.upcast()));
                if !is_in_summary && **node != *target && !details.Open() {
                    details.SetOpen(cx, true);
                }
            }
        }
    }

    fn get_anchor_by_name(&self, cx: &mut JSContext, name: &str) -> Option<DomRoot<Element>> {
        let document_element = self.GetDocumentElement()?;
        self.name_map
            .get_all(cx.no_gc(), document_element.upcast(), &Atom::from(name))
            .iter()
            .find(|element| element.is::<HTMLAnchorElement>())
            .map(|element| DomRoot::from_ref(&**element))
    }

    pub(crate) fn notify_embedder_of_load_completion(&self) {
        if self.window().is_top_level() && !self.loader().aborted() {
            self.send_to_embedder(EmbedderMsg::NotifyLoadStatusChanged(
                self.webview_id(),
                LoadStatus::Complete,
            ));
            self.maybe_fetch_fallback_favicon();
            with_script_thread(|script_thread| script_thread.schedule_tidy_up_after_load());
        }
    }

    /// Set the `readyState` of this [`Document`] to `loading` for the purposes of the
    /// "initialize a document object" part of the specification.
    ///
    /// See <https://html.spec.whatwg.org/multipage/#initialise-the-document-object>.
    pub(crate) fn set_document_readiness_to_loading_for_initialization(&self) {
        // https://html.spec.whatwg.org/multipage/#initialise-the-document-object
        // > such initial about:blank Document are never created by this algorithm
        // TODO(47417): Once "creating a new browsing context" properly exists, remove this check
        if self.is_initial_about_blank() {
            return;
        }

        // From <https://w3c.github.io/navigation-timing/#dom-performancetiming-domloading>:
        // > This attribute must return the time immediately before the user agent sets the
        // > current document readiness to "loading".
        update_with_current_instant(&self.navigation_timing.dom_loading);

        if self.window.is_top_level() {
            let webview_id = self.webview_id();
            self.send_to_embedder(EmbedderMsg::NotifyLoadStatusChanged(
                webview_id,
                LoadStatus::Started,
            ));
            self.send_to_embedder(EmbedderMsg::Status(webview_id, None));
            self.send_to_embedder(EmbedderMsg::SetFavicon(webview_id, None));
        }

        self.ready_state.set(DocumentReadyState::Loading);
    }

    /// <https://html.spec.whatwg.org/multipage/#update-the-current-document-readiness>
    pub(crate) fn update_the_current_document_readiness(
        &self,
        cx: &mut JSContext,
        state: DocumentReadyState,
    ) {
        // Step 1. If document's current document readiness equals readinessValue, then return.
        if self.ready_state.get() == state {
            return;
        }

        // Step 2. Set document's current document readiness to readinessValue.
        self.ready_state.set(state);

        // Step 3. If document is associated with an HTML parser:
        // Step 3.1: Let now be the current high resolution time given document's relevant
        // global object.
        // Note: Handled implicitly by update_with_current_instant.
        match state {
            DocumentReadyState::Loading => {},
            DocumentReadyState::Complete => {
                // This isn't part of the specification, but it's useful to have it here to
                // avoid code duplication.
                self.notify_embedder_of_load_completion();

                // Step 3.2: If readinessValue is "complete", and document's load timing info's
                // DOM complete time is 0, then set document's load timing info's DOM complete
                // time to now.
                // Note: "check for zero" is handled by `.update_with_current_instant`.
                update_with_current_instant(&self.navigation_timing.dom_complete);
            },
            DocumentReadyState::Interactive => {
                // Step 3.3: Otherwise, if readinessValue is "interactive", and document's load timing
                // info's DOM interactive time is 0, then set document's load timing info's DOM
                // interactive time to now.
                // Note: "check for zero" is handled by `.update_with_current_instant`.
                update_with_current_instant(&self.navigation_timing.dom_interactive);
                self.fetch_best_favicon();
            },
        };

        // Step 4. Fire an event named readystatechange at document.
        self.upcast::<EventTarget>()
            .fire_event(cx, atom!("readystatechange"));
    }

    /// Return whether scripting is enabled or not
    /// <https://html.spec.whatwg.org/multipage/#concept-n-script>
    pub(crate) fn scripting_enabled(&self) -> bool {
        // Scripting is enabled for a node node if node's node document's browsing context is non-null,
        // and scripting is enabled for node's relevant settings object.
        self.has_browsing_context() &&
        // Either settings's global object is not a Window object,
        // or settings's global object's associated Document's active sandboxing flag
        // set does not have its sandboxed scripts browsing context flag set.
            !self.has_active_sandboxing_flag(
                SandboxingFlagSet::SANDBOXED_SCRIPTS_BROWSING_CONTEXT_FLAG,
            )
    }

    /// Handles any updates when the document's title has changed.
    pub(crate) fn title_changed(&self) {
        if self.browsing_context().is_some() {
            self.send_title();
            #[cfg(feature = "devtools")]
            if let Some(chan) = self.window.as_global_scope().devtools_chan() {
                let title = String::from(self.Title());
                let _ = chan.send(ScriptToDevtoolsControlMsg::TitleChanged(
                    self.window.pipeline_id(),
                    title,
                ));
            }
        }
    }

    /// Determine the title of the [`Document`] according to the specification at:
    /// <https://html.spec.whatwg.org/multipage/#document.title>. The difference
    /// here is that when the title isn't specified `None` is returned.
    fn title(&self) -> Option<DOMString> {
        let title = self.GetDocumentElement().and_then(|root| {
            if root.namespace() == &ns!(svg) && root.local_name() == &local_name!("svg") {
                // Step 1.
                root.upcast::<Node>()
                    .child_elements()
                    .find(|node| {
                        node.namespace() == &ns!(svg) && node.local_name() == &local_name!("title")
                    })
                    .map(DomRoot::upcast::<Node>)
            } else {
                // Step 2.
                root.upcast::<Node>()
                    .traverse_preorder(ShadowIncluding::No)
                    .find(|node| node.is::<HTMLTitleElement>())
            }
        });

        title.map(|title| {
            // Steps 3-4.
            let value = title.child_text_content();
            DOMString::from(str_join(value.str().split_html_space_characters(), " "))
        })
    }

    /// Sends this document's title to the constellation. Changed for Sanderling: that tells the
    /// embedder, as only the constellation knows whether the tab still shows this document. One
    /// that was left can run on for a while.
    pub(crate) fn send_title(&self) {
        let title = self.title().map(String::from);
        self.window
            .send_to_constellation(ScriptToConstellationMessage::TitleChanged(
                self.window.pipeline_id(),
                title,
            ));
    }

    pub(crate) fn send_to_embedder(&self, msg: EmbedderMsg) {
        let window = self.window();
        window.send_to_embedder(msg);
    }

    pub(crate) fn dirty_all_nodes(&self, no_gc: &NoGC) {
        let root = match self.GetDocumentElement() {
            Some(root) => root,
            None => return,
        };
        // Changed for Sanderling: this does what `Node::dirty` does for each node, but updates the
        // versions of the ancestors only once, and does not dirty the parents of text nodes, which
        // are dirty already.
        root.upcast::<Node>().rev_version(no_gc);
        for node in root
            .upcast::<Node>()
            .traverse_preorder_unrooted(no_gc, ShadowIncluding::Yes)
        {
            if let Some(element) = node.downcast::<Element>() {
                element.restyle(no_gc, NodeDamage::Other);
                if let Some(svg) = element.downcast::<SVGSVGElement>() {
                    svg.fonts_changed();
                }
            } else {
                node.dirty_if_text(no_gc);
            }
        }
    }

    /// Changed for Sanderling: dirty all nodes in the next reflow, because the fonts changed.
    pub(crate) fn fonts_changed(&self) {
        self.fonts_changed.set(true);
        self.add_restyle_reason(RestyleReason::DOMChanged);
    }

    /// Added for Sanderling: use the fonts that have arrived in the next layout, also if the
    /// messages about them still wait behind scripts. Returns whether there are any.
    pub(crate) fn use_arrived_fonts(&self) -> bool {
        let has_new_fonts = self.window().font_context().take_arrived_web_fonts();
        if has_new_fonts {
            self.fonts_changed();
        }
        has_new_fonts
    }

    /// Dirty all nodes if the fonts changed since the last time this was called.
    pub(crate) fn dirty_all_nodes_if_fonts_changed(&self, no_gc: &NoGC) {
        if self.fonts_changed.take() {
            self.dirty_all_nodes(no_gc);
        }
    }

    /// <https://drafts.csswg.org/cssom-view/#document-run-the-scroll-steps>
    pub(crate) fn run_the_scroll_steps(&self, cx: &mut JSContext) {
        // Step 1: For each scrolling box `box` that was scrolled:
        //
        // Changed for Sanderling: boxes that are still moving have not been scrolled yet.
        let boxes_that_were_scrolled: Vec<_> = self
            .pending_scroll_events
            .borrow()
            .iter()
            .filter_map(|pending_event| {
                if &*pending_event.event == "scroll" {
                    Some(pending_event.target.as_rooted())
                } else {
                    None
                }
            })
            .collect();

        for target in boxes_that_were_scrolled.into_iter() {
            // Step 1.2: If box belongs to a snap container, snapcontainer, run the
            // update scrollsnapchange targets steps for snapcontainer.
            // Sanderling: `snapped_boxes` has them.

            if !self.is_scrolling(&target) {
                self.add_scroll_end(&target);
            }
        }

        // Changed for Sanderling: the snap events come before the others, not in their midst.
        self.fire_snap_events(cx);

        // Step 2: For each item (target, type) in doc’s pending scroll events, in
        // the order they were added to the list, run these substeps:
        rooted_vec!(let pending_scroll_events <- self.pending_scroll_events.take().into_iter());
        for pending_event in pending_scroll_events.iter() {
            // Step 2.1: If target is a Document, and type is "scroll" or "scrollend",
            // fire an event named type that bubbles at target.
            let event = pending_event.event.clone();
            if pending_event.target.is::<Document>() {
                pending_event.target.fire_bubbling_event(cx, event);
            }
            // Steps 2.2 and 2.3 are in `fire_snap_events`.
            //
            // Step 2.4: Otherwise, fire an event named type at target.
            else {
                pending_event.target.fire_event(cx, event);
            }
        }

        // Step 3. Empty doc’s pending scroll events.
        // Note: This is done above.
    }

    /// Steps 1.3 and 1.4 of <https://drafts.csswg.org/cssom-view/#document-run-the-scroll-steps>
    pub(crate) fn add_scroll_end(&self, target: &EventTarget) {
        // Step 1.3: If (target, "scrollend") is already in doc’s pending scroll
        // events, abort these steps.
        let mut pending_scroll_events = self.pending_scroll_events.borrow_mut();
        let event = "scrollend".into();
        if pending_scroll_events
            .iter()
            .any(|existing| existing.equivalent(target, &event))
        {
            return;
        }

        // > Step 1.4: Append (target, "scrollend") to doc’s pending scroll events.
        pending_scroll_events.push(PendingScrollEvent {
            target: Dom::from_ref(target),
            event,
        });
    }

    pub(crate) fn ongoing_scrolls(&self) -> &DomRefCell<Vec<OngoingScroll>> {
        &self.ongoing_scrolls
    }

    pub(crate) fn snapped_boxes(&self) -> &DomRefCell<Vec<SnappedBox>> {
        &self.snapped_boxes
    }

    pub(crate) fn new_snap_containers(&self) -> &DomRefCell<Vec<Dom<EventTarget>>> {
        &self.new_snap_containers
    }

    pub(crate) fn layout_moved_snapped_boxes(&self) -> &Cell<bool> {
        &self.layout_moved_snapped_boxes
    }

    pub(crate) fn awaited_scrolls(&self) -> &DomRefCell<Vec<AwaitedScrolls>> {
        &self.awaited_scrolls
    }

    pub(crate) fn started_scrolls(&self) -> &DomRefCell<Option<Vec<Dom<EventTarget>>>> {
        &self.started_scrolls
    }

    /// Added for Sanderling: the element that the fragment of the address names.
    pub(crate) fn target_element(&self) -> Option<DomRoot<Element>> {
        self.target_element.get()
    }

    /// <https://drafts.csswg.org/cssom-view/#scrolling-events>
    ///
    /// > Whenever a viewport gets scrolled (whether in response to user interaction or
    /// > by an API), the user agent must run these steps:
    pub(crate) fn handle_viewport_scroll_event(&self) {
        // Step 1: Let doc be the viewport’s associated Document.
        //
        // Note: This is self.

        // >> Step 2: If doc is a snap container, run the steps to update scrollsnapchanging targets
        // > for doc with doc’s eventual snap target in the block axis as newBlockTarget and
        // > doc’s eventual snap target in the inline axis as newInlineTarget.
        //
        // Sanderling: this is in `fire_snap_events`.

        // Steps 3 and 4 are shared with other scroll targets.
        self.finish_handle_scroll_event(self.upcast());
    }

    /// <https://drafts.csswg.org/cssom-view/#scrolling-events>
    ///
    /// These are the shared steps 3 and 4 from all scroll targets listed in the
    /// first section of the specification.
    pub(crate) fn finish_handle_scroll_event(&self, event_target: &EventTarget) {
        // Step 3.
        // > If the element is already in doc’s pending scroll event targets, abort these steps.
        let event = "scroll".into();
        if self
            .pending_scroll_events
            .borrow()
            .iter()
            .any(|existing| existing.equivalent(event_target, &event))
        {
            return;
        }

        // Step 4.
        // > Append the element to doc’s pending scroll event targets.
        self.pending_scroll_events
            .borrow_mut()
            .push(PendingScrollEvent {
                target: Dom::from_ref(event_target),
                event: "scroll".into(),
            });
    }

    /// <https://dom.spec.whatwg.org/#converting-nodes-into-a-node>
    pub(crate) fn node_from_nodes_and_strings(
        &self,
        cx: &mut JSContext,
        mut nodes: Vec<NodeOrString>,
    ) -> Fallible<DomRoot<Node>> {
        if nodes.len() == 1 {
            Ok(match nodes.pop().unwrap() {
                NodeOrString::Node(node) => node,
                NodeOrString::String(string) => DomRoot::upcast(self.CreateTextNode(cx, string)),
            })
        } else {
            let fragment = DomRoot::upcast::<Node>(self.CreateDocumentFragment(cx));
            for node in nodes {
                match node {
                    NodeOrString::Node(node) => {
                        fragment.AppendChild(cx, &node)?;
                    },
                    NodeOrString::String(string) => {
                        let node = DomRoot::upcast::<Node>(self.CreateTextNode(cx, string));
                        // No try!() here because appending a text node
                        // should not fail.
                        fragment.AppendChild(cx, &node).unwrap();
                    },
                }
            }
            Ok(fragment)
        }
    }

    pub(crate) fn get_body_attribute(&self, local_name: &LocalName) -> DOMString {
        match self.GetBody() {
            Some(ref body) if body.is_body_element() => {
                body.upcast::<Element>().get_string_attribute(local_name)
            },
            _ => DOMString::new(),
        }
    }

    pub(crate) fn set_body_attribute(
        &self,
        cx: &mut JSContext,
        local_name: &LocalName,
        value: DOMString,
    ) {
        if let Some(ref body) = self.GetBody().filter(|elem| elem.is_body_element()) {
            let body = body.upcast::<Element>();
            let value = body.parse_attribute(&ns!(), local_name, value);
            body.set_attribute(cx, local_name, value);
        }
    }

    pub(crate) fn set_current_script(&self, script: Option<&Element>) {
        self.current_script.set(script);
    }

    /// <https://html.spec.whatwg.org/multipage/#has-a-style-sheet-that-is-blocking-scripts>
    pub(crate) fn has_a_stylesheet_that_is_blocking_scripts(&self) -> bool {
        !self.script_blocking_stylesheet_set.borrow().is_empty()
    }

    pub(crate) fn add_script_blocking_stylesheet(&self, id: StylesheetContextId) {
        self.script_blocking_stylesheet_set.borrow_mut().insert(id);
    }

    pub(crate) fn remove_script_blocking_stylesheet(&self, id: StylesheetContextId) {
        self.script_blocking_stylesheet_set
            .borrow_mut()
            .shift_remove(&id);
    }

    pub(crate) fn render_blocking_element_count(&self) -> u32 {
        self.render_blocking_element_count.get()
    }

    /// <https://html.spec.whatwg.org/multipage/#block-rendering>
    pub(crate) fn increment_render_blocking_element_count(&self) {
        // Step 1. Let document be el's node document.
        //
        // That's self

        // Step 2. If document allows adding render-blocking elements,
        // then append el to document's render-blocking element set.
        assert!(self.allows_adding_render_blocking_elements());
        let count_cell = &self.render_blocking_element_count;
        count_cell.set(count_cell.get() + 1);
    }

    /// <https://html.spec.whatwg.org/multipage/#unblock-rendering>
    pub(crate) fn decrement_render_blocking_element_count(&self) {
        // Step 1. Let document be el's node document.
        //
        // That's self

        // Step 2. Remove el from document's render-blocking element set.
        let count_cell = &self.render_blocking_element_count;
        assert!(count_cell.get() > 0);
        count_cell.set(count_cell.get() - 1);
    }

    /// <https://html.spec.whatwg.org/multipage/#allows-adding-render-blocking-elements>
    pub(crate) fn allows_adding_render_blocking_elements(&self) -> bool {
        // > A Document document allows adding render-blocking elements
        // > if document's content type is "text/html" and the body element of document is null.
        self.is_html_document && self.GetBody().is_none()
    }

    /// <https://html.spec.whatwg.org/multipage/#render-blocked>
    pub(crate) fn is_render_blocked(&self) -> bool {
        // > A Document document is render-blocked if both of the following are true:
        // > document's render-blocking element set is non-empty,
        // > or document allows adding render-blocking elements.
        self.render_blocking_element_count() > 0 ||
            self.active_view_transition
                .get()
                .is_some_and(|transition| transition.suppresses_rendering())
        // TODO: add `allows_adding_render_blocking_elements` which currently breaks for empty iframes
        // > The current high resolution time given document's relevant global object
        // has not exceeded an implementation-defined timeout value.
        // TODO
    }

    pub(crate) fn invalidate_stylesheets(&self, no_gc: &NoGC) {
        self.has_unknown_stylesheet_changes.set(true);
        self.note_stylesheet_change(no_gc);
    }

    /// Sanderling: call this instead of [`Self::invalidate_stylesheets`] when layout knows what has
    /// changed. Then only the elements that the change may matter for get new styles.
    pub(crate) fn note_stylesheet_change(&self, no_gc: &NoGC) {
        self.stylesheets.borrow_mut().force_dirty(OriginSet::all());

        // Mark the document element dirty so a reflow will be performed.
        if let Some(element) = self.GetDocumentElement() {
            element.upcast::<Node>().dirty(no_gc, NodeDamage::Style);
        }
    }

    /// Whether or not this `Document` has any active requestAnimationFrame callbacks
    /// registered.
    pub(crate) fn has_active_request_animation_frame_callbacks(&self) -> bool {
        !self.animation_frame_list.borrow().is_empty()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-window-requestanimationframe>
    pub(crate) fn request_animation_frame(&self, callback: AnimationFrameCallback) -> u32 {
        let ident = self.animation_frame_ident.get() + 1;
        self.animation_frame_ident.set(ident);

        let had_animation_frame_callbacks;
        {
            let mut animation_frame_list = self.animation_frame_list.borrow_mut();
            had_animation_frame_callbacks = !animation_frame_list.is_empty();
            animation_frame_list.push_back((ident, Some(callback)));
        }

        // No need to send a `ChangeRunningAnimationsState` if we're running animation callbacks:
        // we're guaranteed to already be in the "animation callbacks present" state.
        //
        // This reduces CPU usage by avoiding needless thread wakeups in the common case of
        // repeated rAF.
        if !self.running_animation_callbacks.get() && !had_animation_frame_callbacks {
            self.window().send_to_constellation(
                ScriptToConstellationMessage::ChangeRunningAnimationsState(
                    AnimationState::AnimationCallbacksPresent,
                ),
            );
        }

        ident
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-window-cancelanimationframe>
    pub(crate) fn cancel_animation_frame(&self, ident: u32) {
        let mut list = self.animation_frame_list.borrow_mut();
        if let Some(pair) = list.iter_mut().find(|pair| pair.0 == ident) {
            pair.1 = None;
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#run-the-animation-frame-callbacks>
    pub(crate) fn run_the_animation_frame_callbacks(&self, cx: &mut CurrentRealm) {
        self.running_animation_callbacks.set(true);
        let timing = self.global().performance(cx).Now();

        let num_callbacks = self.animation_frame_list.borrow().len();
        if num_callbacks > 0 {
            // Sanderling: keeps garbage collections from throwing away the compiled code of a page
            // that is animating. Its scripts would run several times slower for seconds after.
            #[expect(unsafe_code)]
            unsafe {
                NotifyAnimationActivity(self.window().reflector().get_jsobject().get());
            }
        }
        for _ in 0..num_callbacks {
            rooted!(&in(cx) let maybe_callback = self
                .animation_frame_list
                .borrow_mut()
                .pop_front()
                .unwrap()
                .1);
            if let Some(ref callback) = *maybe_callback {
                let _step = Step::new("animation frame callback");
                callback.call(cx, self, *timing);
            }
        }
        self.running_animation_callbacks.set(false);

        if self.animation_frame_list.borrow().is_empty() {
            self.window().send_to_constellation(
                ScriptToConstellationMessage::ChangeRunningAnimationsState(
                    AnimationState::AnimationCallbacksAbsent,
                ),
            );
        }
    }

    pub(crate) fn policy_container(&self) -> Ref<'_, StdArc<PolicyContainer>> {
        self.policy_container.borrow()
    }

    pub(crate) fn set_policy_container(&self, policy_container: StdArc<PolicyContainer>) {
        *self.policy_container.borrow_mut() = policy_container;
        self.update_upgrade_insecure_navigations_set();
    }

    /// Marks the document's agent cluster as origin-keyed (from `Origin-Agent-Cluster: ?1`).
    pub(crate) fn set_origin_keyed(&self, origin_keyed: bool) {
        self.origin_keyed.set(origin_keyed);
    }

    pub(crate) fn set_csp_list(&self, csp_list: Option<CspList>) {
        StdArc::make_mut(&mut *self.policy_container.borrow_mut()).set_csp_list(csp_list);
        self.update_upgrade_insecure_navigations_set();
    }

    /// <https://w3c.github.io/webappsec-upgrade-insecure-requests/#delivery> Step 3-4
    fn update_upgrade_insecure_navigations_set(&self) {
        if let Some(csp_list) = self.get_csp_list().as_ref() {
            for policy in &csp_list.0 {
                if policy.contains_a_directive_whose_name_is("upgrade-insecure-requests") &&
                    policy.disposition == PolicyDisposition::Enforce
                {
                    if let ImmutableOrigin::Tuple(_, host, port) = self.url.borrow().origin() {
                        let tuple = UpgradeInsecureNavigations {
                            host: host.to_string(),
                            port,
                        };
                        let global_scope = self.window.as_global_scope();

                        global_scope
                            .script_to_constellation_chan()
                            .send(ScriptToConstellationMessage::AddTupleToUpgradeInsecureNavigationsSet(tuple.clone()))
                            .unwrap();
                        global_scope
                            .upgrade_insecure_navigations_set_mut()
                            .insert(tuple);
                    }
                    return;
                }
            }
        }
    }

    /// <https://www.w3.org/TR/CSP/#enforced>
    pub(crate) fn enforce_csp_policy(&self, policy: CspPolicy) {
        // > A policy is enforced or monitored for a global object by inserting it into the global object’s CSP list.
        let mut csp_list = self.get_csp_list().clone().unwrap_or(CspList(vec![]));
        csp_list.push(policy);
        StdArc::make_mut(&mut *self.policy_container.borrow_mut()).set_csp_list(Some(csp_list));
    }

    pub(crate) fn get_csp_list(&self) -> Ref<'_, Option<CspList>> {
        Ref::map(self.policy_container.borrow(), |policy_container| {
            &policy_container.csp_list
        })
    }

    pub(crate) fn preloaded_resources(&self) -> std::cell::Ref<'_, PreloadedResources> {
        self.preloaded_resources.borrow()
    }

    pub(crate) fn insert_preloaded_resource(&self, key: PreloadKey, preload_id: PreloadId) {
        self.preloaded_resources
            .borrow_mut()
            .insert(key, preload_id);
    }

    pub(crate) fn fetch_blocking<Listener: FetchResponseListener>(
        &self,
        load: LoadType,
        request: RequestBuilder,
        listener: Listener,
    ) {
        self.loader_mut().add_blocking_load(load);
        self.fetch_background(request, listener);
    }

    pub(crate) fn fetch_background<Listener: FetchResponseListener>(
        &self,
        request_builder: RequestBuilder,
        listener: Listener,
    ) {
        let networking_task_source = self
            .owner_global()
            .task_manager()
            .networking_task_source()
            .to_sendable();
        self.window()
            .as_global_scope()
            .fetch(request_builder, listener, networking_task_source);
    }

    pub(crate) fn fetch_favicon<Listener: FetchResponseListener>(
        &self,
        request_builder: RequestBuilder,
        listener: Listener,
    ) {
        let networking_task_source = self
            .owner_global()
            .task_manager()
            .networking_task_source()
            .to_sendable();
        self.window().as_global_scope().fetch_favicon(
            request_builder,
            listener,
            networking_task_source,
        );
    }

    /// <https://fetch.spec.whatwg.org/#deferred-fetch-control-document>
    fn deferred_fetch_control_document(&self) -> DomRoot<Document> {
        // If document’ node navigable’s container document is null
        // or a document whose origin is not same origin with document, then return document;
        // otherwise, return the deferred-fetch control document given document’s node navigable’s container document.
        //
        // One in another process is never of the same origin.
        let container = self.window().window_proxy().frame_element().map(|container| container.owner_document());
        match container {
            Some(container) if container.origin().same_origin(&*self.origin()) => {
                container.deferred_fetch_control_document()
            },
            _ => DomRoot::from_ref(self),
        }
    }

    /// Added for Sanderling: this page and those in its frames, as far as they share its quota for
    /// deferred fetches, and all frames in them.
    fn deferred_fetch_group(&self) -> (Vec<DomRoot<Document>>, Vec<DomRoot<HTMLIFrameElement>>) {
        let mut documents = vec![DomRoot::from_ref(self)];
        let mut frames = Vec::new();
        let mut next = 0;
        while let Some(document) = documents.get(next).cloned() {
            for frame in document.iframes().iter() {
                documents.extend(frame.document_of_same_origin());
                frames.push(frame);
            }
            next += 1;
        }
        (documents, frames)
    }

    pub(crate) fn set_reserved_deferred_fetch(&self, bytes: u32) {
        self.reserved_deferred_fetch.set(bytes);
    }

    /// Steps 2 to 4 of <https://fetch.spec.whatwg.org/#reserve-deferred-fetch-quota>, for a frame in
    /// this page that goes to a page of this origin. `features` is what it allows there.
    pub(crate) fn deferred_fetch_quota_for_frame(
        &self,
        features: &FrameFeatures,
        origin: &ImmutableOrigin,
    ) -> u32 {
        // Step 2. Let controlDocument be container’s node document’s deferred-fetch control document.
        let control_document = self.deferred_fetch_control_document();
        // Step 3. If the inherited policy for "deferred-fetch", container and originToNavigateTo is "Enabled",
        // and the available deferred-fetch quota for controlDocument is equal or greater than
        // normal quota, then set container’s reserved deferred-fetch quota to normal quota and return.
        if features.allow(FrameFeature::DeferredFetch, origin) &&
            control_document.available_deferred_fetch_quota(None) >= NORMAL_DEFERRED_FETCH_QUOTA as isize
        {
            return NORMAL_DEFERRED_FETCH_QUOTA;
        }
        // Step 4. If all of the following conditions are true:
        // - controlDocument’s node navigable is a top-level traversable;
        // - the inherited policy for "deferred-fetch-minimal", container and originToNavigateTo is "Enabled"; and
        // - the size of controlDocument’s node navigable’s descendant navigables, removing any navigable
        //   whose navigable container’s reserved deferred-fetch quota is not minimal quota,
        //   is less than quota reserved for deferred-fetch-minimal / minimal quota,
        if !control_document.window().is_top_level() ||
            !features.allow(FrameFeature::DeferredFetchMinimal, origin)
        {
            return 0;
        }
        let (_, frames) = control_document.deferred_fetch_group();
        let count = frames
            .iter()
            .filter(|frame| frame.reserved_deferred_fetch() == MINIMAL_DEFERRED_FETCH_QUOTA)
            .count();
        // then set container’s reserved deferred-fetch quota to minimal quota.
        if count < (RESERVED_FOR_MINIMAL_DEFERRED_FETCH / MINIMAL_DEFERRED_FETCH_QUOTA) as usize {
            MINIMAL_DEFERRED_FETCH_QUOTA
        } else {
            0
        }
    }

    /// <https://fetch.spec.whatwg.org/#available-deferred-fetch-quota>
    pub(crate) fn available_deferred_fetch_quota(&self, origin: Option<&ImmutableOrigin>) -> isize {
        // Step 1. Let controlDocument be document’s deferred-fetch control document.
        let control_document = self.deferred_fetch_control_document();
        // Step 2. Let navigable be controlDocument’s node navigable.
        // Step 3. Let isTopLevel be true if controlDocument’s node navigable
        // is a top-level traversable; otherwise false.
        let is_top_level = control_document.window().is_top_level();
        // Step 4. Let deferredFetchAllowed be true if controlDocument is allowed
        // to use the policy-controlled feature "deferred-fetch"; otherwise false.
        let deferred_fetch_allowed = control_document.allows(FrameFeature::DeferredFetch);
        // Step 5. Let deferredFetchMinimalAllowed be true if controlDocument
        // is allowed to use the policy-controlled feature "deferred-fetch-minimal"; otherwise false.
        let deferred_fetch_minimal_allowed =
            control_document.allows(FrameFeature::DeferredFetchMinimal);
        // Changed for Sanderling: what the container has reserved has come with the page, as the
        // container can be in another process.
        let reserved = control_document.reserved_deferred_fetch.get();
        // Step 6. Let quota be the result of the first matching statement:
        let mut quota = match is_top_level {
            // isTopLevel is true and deferredFetchAllowed is false
            true if !deferred_fetch_allowed => 0,
            // isTopLevel is true and deferredFetchMinimalAllowed is false
            true if !deferred_fetch_minimal_allowed => 640 * 1024,
            // isTopLevel is true
            true => 640 * 1024 - RESERVED_FOR_MINIMAL_DEFERRED_FETCH,
            // deferredFetchAllowed is true, and navigable’s navigable container’s
            // reserved deferred-fetch quota is normal quota
            _ if deferred_fetch_allowed && reserved == NORMAL_DEFERRED_FETCH_QUOTA => reserved,
            // deferredFetchMinimalAllowed is true, and navigable’s navigable container’s
            // reserved deferred-fetch quota is minimal quota
            _ if deferred_fetch_minimal_allowed && reserved == MINIMAL_DEFERRED_FETCH_QUOTA => {
                reserved
            },
            // Otherwise
            _ => 0,
        } as isize;
        // Step 7. Let quotaForRequestOrigin be 64 kibibytes.
        let mut quota_for_request_origin = 64 * 1024_isize;
        // Step 8. For each navigable in controlDocument’s node navigable’s
        // inclusive descendant navigables whose active document’s deferred-fetch control document is controlDocument:
        let (documents, frames) = control_document.deferred_fetch_group();
        // Step 8.1. For each container in navigable’s active document’s shadow-including inclusive descendants
        // which is a navigable container, decrement quota by container’s reserved deferred-fetch quota.
        //
        // Changed for Sanderling: without the minimal ones, for which step 6 has left out 128
        // kibibytes already. The text counts them twice, and its own example does not.
        for frame in frames {
            if frame.reserved_deferred_fetch() == NORMAL_DEFERRED_FETCH_QUOTA {
                quota -= NORMAL_DEFERRED_FETCH_QUOTA as isize;
            }
        }
        // Step 8.2. For each deferred fetch record deferredRecord of navigable’s active document’s
        // relevant settings object’s fetch group’s deferred fetch records:
        for document in documents {
            for deferred_fetch in document.window().as_global_scope().fetch_group().deferred_fetches() {
                // Step 8.2.1. If deferredRecord’s invoke state is not "pending", then continue.
                if deferred_fetch.invoke_state.get() != DeferredFetchRecordInvokeState::Pending {
                    continue;
                }
                // Step 8.2.2. Let requestLength be the total request length of deferredRecord’s request.
                let request_length = deferred_fetch.request.total_request_length();
                // Step 8.2.3. Decrement quota by requestLength.
                quota -= request_length as isize;
                // Step 8.2.4. If deferredRecord’s request’s URL’s origin is same origin with origin,
                // then decrement quotaForRequestOrigin by requestLength.
                if origin.is_some_and(|origin| deferred_fetch.request.url().origin() == *origin) {
                    quota_for_request_origin -= request_length as isize;
                }
            }
        }
        // Step 9. If quota is equal or less than 0, then return 0.
        if quota <= 0 {
            return 0;
        }
        // Step 10. If quota is less than quotaForRequestOrigin, then return quota.
        if quota < quota_for_request_origin {
            return quota;
        }
        // Step 11. Return quotaForRequestOrigin.
        quota_for_request_origin
    }

    /// <https://html.spec.whatwg.org/multipage/#update-document-for-history-step-application>
    pub(crate) fn update_document_for_history_step_application(
        &self,
        old_url: &ServoUrl,
        new_url: &ServoUrl,
    ) {
        // Step 6. If documentsEntryChanged is true, then:
        //
        // It is right now since we already have a document and a new_url

        // Step 6.1. Let oldURL be document's latest entry's URL.
        // Passed in as argument

        // Step 6.2. Set document's latest entry to entry.
        // TODO
        // Step 6.3. Restore the history object state given document and entry.
        // TODO
        // Step 6.4. If documentIsNew is false, then:
        // TODO
        // Step 6.4.1. Assert: navigationType is not null.
        // TODO
        // Step 6.4.2. Update the navigation API entries for a same-document navigation given navigation, entry, and navigationType.
        // TODO
        // Step 6.4.3. Fire an event named popstate at document's relevant global object, using PopStateEvent,
        // with the state attribute initialized to document's history object's state and hasUAVisualTransition
        // initialized to true if a visual transition, to display a cached rendered state of the latest entry, was done by the user agent.
        // TODO
        // Step 6.4.4. Restore persisted state given entry.
        // TODO

        // Step 6.4.5. If oldURL's fragment is not equal to entry's URL's fragment,
        // then queue a global task on the DOM manipulation task source given document's relevant global object
        // to fire an event named hashchange at document's relevant global object, using HashChangeEvent,
        // with the oldURL attribute initialized to the serialization of oldURL
        // and the newURL attribute initialized to the serialization of entry's URL.
        if old_url.as_url()[Position::BeforeFragment..] !=
            new_url.as_url()[Position::BeforeFragment..]
        {
            let window = Trusted::new(self.owner_window().deref());
            let old_url = old_url.to_string();
            let new_url = new_url.to_string();
            self.owner_global()
                .task_manager()
                .dom_manipulation_task_source()
                .queue(task!(hashchange_event: move |cx| {
                        let window = window.root();
                        HashChangeEvent::new(
                            cx,
                            &window,
                            atom!("hashchange"),
                            false,
                            false,
                            old_url,
                            new_url,
                        )
                        .upcast::<Event>()
                        .fire(cx, window.upcast());
                }));
        }
    }

    pub(crate) fn finish_load_for_dropped_blocker(&self, load: LoadType) {
        let this = Trusted::new(self);
        self.owner_global()
            .task_manager()
            .dom_manipulation_task_source()
            .queue(task!(check_finished_load: move |cx| {
                this.root().finish_load(load, cx);
            }));
    }

    /// Step 8 of <https://html.spec.whatwg.org/multipage/#the-end>
    /// <https://html.spec.whatwg.org/multipage/#delay-the-load-event>
    pub(crate) fn finish_load(&self, load: LoadType, cx: &mut JSContext) {
        // This does not delay the load event anymore.
        debug!("Document {:?} got finish_load: {:?}", self.url(), load);
        self.loader.borrow_mut().finish_load(&load);

        match load {
            LoadType::Stylesheet(_) => {
                // A stylesheet finishing to load may unblock any pending
                // parsing-blocking script or deferred script.
                self.process_pending_parsing_blocking_script(cx);

                // Step 3.
                self.process_deferred_scripts(cx);
            },
            LoadType::PageSource(_) => {
                // We finished loading the page, so if the `Window` is still waiting for
                // the first layout, allow it.
                if self.has_browsing_context && self.is_fully_active() {
                    self.window()
                        .allow_layout_if_necessary(cx, PerformReflow::Yes);
                }

                // Deferred scripts have to wait for page to finish loading,
                // this is the first opportunity to process them.

                // Step 3.
                self.process_deferred_scripts(cx);
            },
            _ => {},
        }

        // Step 8. Spin the event loop until there is nothing that delays the load event in the Document.
        let document = Trusted::new(self);
        self.owner_global()
            .task_manager()
            .dom_manipulation_task_source()
            .queue(task!(wait_for_load_blockers: move |cx| {
                document.root().wait_until_load_blockers_have_resolved(cx);
            }));
    }

    /// Sanderling: <https://html.spec.whatwg.org/multipage/#the-end> for a document that has no
    /// browsing context and no scripts, such as one that a `DOMParser` made from plain markup. Such a
    /// document only has its two events and its readiness to go through, so one task does for
    /// steps 5 to 8, where [`Self::finish_load`] needs several.
    pub(crate) fn finish_load_without_browsing_context(&self) {
        debug_assert!(!self.has_browsing_context);
        debug_assert!(self.deferred_scripts.is_empty() && self.has_finished_all_asap_scripts());

        let document = Trusted::new(self);
        self.owner_global()
            .task_manager()
            .dom_manipulation_task_source()
            .queue(task!(finish_document_without_browsing_context: move |cx| {
                let document = document.root();
                update_with_current_instant(&document.navigation_timing.dom_content_loaded_event_start);
                document.upcast::<EventTarget>().fire_bubbling_event(cx, atom!("DOMContentLoaded"));
                update_with_current_instant(&document.navigation_timing.dom_content_loaded_event_end);
                document.current_the_end_loading_phase
                    .set(TheEndLoadingPhase::WaitingForLoadEventBlockers);
                document.wait_until_load_blockers_have_resolved(cx);
            }));
    }

    /// <https://html.spec.whatwg.org/multipage/#checking-if-unloading-is-canceled>
    pub(crate) fn check_if_unloading_is_cancelled(
        &self,
        cx: &mut JSContext,
        recursive_flag: bool,
    ) -> bool {
        // TODO: Step 1, increase the event loop's termination nesting level by 1.
        // Step 2
        self.incr_ignore_opens_during_unload_counter();
        // Step 3-5.
        let beforeunload_event = BeforeUnloadEvent::new(
            cx,
            &self.window,
            atom!("beforeunload"),
            EventBubbles::Bubbles,
            EventCancelable::Cancelable,
        );
        let event = beforeunload_event.upcast::<Event>();
        event.set_trusted(true);
        let event_target = self.window.upcast::<EventTarget>();
        let has_listeners = event_target.has_listeners_for(&atom!("beforeunload"));
        self.window.dispatch_event_with_target_override(cx, event);
        // TODO: Step 6, decrease the event loop's termination nesting level by 1.
        // Step 7
        if has_listeners {
            self.salvageable.set(false);
        }
        let mut can_unload = true;
        // TODO: Step 8, also check sandboxing modals flag.
        let default_prevented = event.DefaultPrevented();
        let return_value_not_empty = !event
            .downcast::<BeforeUnloadEvent>()
            .unwrap()
            .ReturnValue()
            .is_empty();
        // Sanderling: only once the user has done something with the page. Otherwise every page could
        // hold on to its visitors.
        if (default_prevented || return_value_not_empty) && self.window.has_sticky_activation() {
            let (chan, port) = generic_channel::channel().expect("Failed to create IPC channel!");
            let msg = EmbedderMsg::AllowUnload(self.webview_id(), chan);
            self.send_to_embedder(msg);
            // Sanderling: without an answer, such as when the browser closes, it may go.
            can_unload = !matches!(port.recv(), Ok(AllowOrDeny::Deny));
        }
        // Step 9
        if !recursive_flag {
            // `check_if_unloading_is_cancelled` might cause futher modifications to the DOM so collecting here prevents
            // a double borrow if the `IFrameCollection` needs to be validated again.
            let iframes: Vec<_> = self.iframes().iter().collect();
            for iframe in &iframes {
                // TODO: handle the case of cross origin iframes.
                // Sanderling: the page in the frame, and not this one once more.
                let Some(document) = iframe.GetContentDocument() else {
                    continue;
                };
                can_unload = document.check_if_unloading_is_cancelled(cx, true);
                if !document.salvageable() {
                    self.salvageable.set(false);
                }
                if !can_unload {
                    break;
                }
            }
        }
        // Step 10
        self.decr_ignore_opens_during_unload_counter();
        can_unload
    }

    /// <https://html.spec.whatwg.org/multipage/#unload-a-document>
    pub(crate) fn unload(&self, cx: &mut JSContext, recursive_flag: bool) {
        if self.window_detached() {
            return;
        }

        // Added for Sanderling: for when the page is not kept until the user comes back.
        if self.window.is_top_level() && !recursive_flag {
            let position = self.window.scroll_offset_without_reflow();
            let _ = (self.window.as_global_scope().script_to_constellation_chan())
                .send(ScriptToConstellationMessage::LeftAt(position.x, position.y));
        }

        // TODO: Step 1, increase the event loop's termination nesting level by 1.
        // Step 2
        self.incr_ignore_opens_during_unload_counter();
        if !recursive_flag {
            self.tell_of_next_page(cx, None, None);
        }
        // Step 3-6 If oldDocument's page showing is true:
        if self.page_showing.get() {
            // Set oldDocument's page showing to false.
            self.page_showing.set(false);
            // Fire a page transition event named pagehide at oldDocument's relevant global object with oldDocument's
            // salvageable state.
            let event = PageTransitionEvent::new(
                cx,
                &self.window,
                atom!("pagehide"),
                true,                  // bubbles
                true,                  // cancelable
                self.salvageable.get(), // persisted
            );
            let event = event.upcast::<Event>();
            event.set_trusted(true);
            self.window.dispatch_event_with_target_override(cx, event);
            // Step 6 Update the visibility state of oldDocument to "hidden".
            self.update_visibility_state(cx, DocumentVisibilityState::Hidden);
        }
        self.leave_view_transition(cx);
        // Step 7
        if !self.fired_unload.get() {
            let event = Event::new(
                cx,
                self.window.upcast(),
                atom!("unload"),
                EventBubbles::Bubbles,
                EventCancelable::Cancelable,
            );
            event.set_trusted(true);
            let event_target = self.window.upcast::<EventTarget>();
            let has_listeners = event_target.has_listeners_for(&atom!("unload"));
            self.window.dispatch_event_with_target_override(cx, &event);
            self.fired_unload.set(true);
            // Step 9
            if has_listeners {
                self.salvageable.set(false);
            }
        }
        // TODO: Step 8, decrease the event loop's termination nesting level by 1.

        // Step 13
        if !recursive_flag {
            // `unload` might cause futher modifications to the DOM so collecting here prevents
            // a double borrow if the `IFrameCollection` needs to be validated again.
            let iframes: Vec<_> = self.iframes().iter().collect();
            for iframe in &iframes {
                // TODO: handle the case of cross origin iframes.
                let document = iframe.owner_document();
                document.unload(cx, true);
                if !document.salvageable() {
                    self.salvageable.set(false);
                }
            }
        }

        // Step 18. Run any unloading document cleanup steps for oldDocument that are defined by this specification and other applicable specifications.
        self.unloading_cleanup_steps(cx);

        // https://w3c.github.io/FileAPI/#lifeTime
        self.window.as_global_scope().clean_up_all_file_resources();

        // Step 15, End
        self.decr_ignore_opens_during_unload_counter();

        // Step 20. If oldDocument's salvageable state is false, then destroy oldDocument.
        // TODO
    }

    /// <https://html.spec.whatwg.org/multipage/#completely-finish-loading>
    fn completely_finish_loading(&self) {
        // Step 1. Assert: document's browsing context is non-null.
        // TODO: Adding this assert fails a lot of tests

        // Step 2. Set document's completely loaded time to the current time.
        self.completely_loaded.set(true);
        // Step 3. Let container be document's node navigable's container.
        // TODO

        // Step 4. If container is an iframe element, then queue an element task
        // on the DOM manipulation task source given container to run the iframe load event steps given container.
        //
        // Note: this will also result in the "iframe-load-event-steps" being run.
        // https://html.spec.whatwg.org/multipage/#iframe-load-event-steps
        self.notify_constellation_that_load_finished(false /* aborted */);

        // Step 5. Otherwise, if container is non-null, then queue an element task on the DOM manipulation task source
        // given container to fire an event named load at container.
        // TODO

        // Step 13 of https://html.spec.whatwg.org/multipage/#shared-declarative-refresh-steps
        //
        // At least time seconds have elapsed since document's completely loaded time,
        // adjusted to take into account user or user agent preferences.
        if let Some(DeclarativeRefresh::PendingLoad {
            url,
            time,
            from_meta_element,
        }) = &*self.declarative_refresh.borrow()
        {
            self.window.as_global_scope().schedule_callback(
                OneshotTimerCallback::RefreshRedirectDue(RefreshRedirectDue {
                    url: url.clone(),
                    from_meta_element: *from_meta_element,
                }),
                Duration::from_secs(*time),
            );
        }
    }

    /// Step 9 of <https://html.spec.whatwg.org/multipage/#the-end>
    fn queue_document_completion(&self, cx: &mut JSContext) {
        // The initial about:blank document passes through
        // https://html.spec.whatwg.org/multipage/#creating-a-new-browsing-context
        // instead of the steps used by other documents.
        assert!(!self.is_initial_about_blank());

        self.loader.borrow_mut().inhibit_events();

        // The rest will ever run only once per document.

        // Step 9. Queue a global task on the DOM manipulation task source given
        // the Document's relevant global object to run the following steps:
        debug!("Document loads are complete.");
        let document = Trusted::new(self);
        self.owner_global()
            .task_manager()
            .dom_manipulation_task_source()
            .queue(task!(fire_load_event: move |cx| {
                let document = document.root();
                // Step 9.3. Let window be the Document's relevant global object.
                let window = document.window();
                if !window.is_alive() || document.window_detached() {
                    return;
                }

                // Step 9.1. Update the current document readiness to "complete".
                // This must happen even if the load was stopped.
                document.update_the_current_document_readiness(cx, DocumentReadyState::Complete);

                // The document may have been stopped after this task was queued.
                //
                // The HTML specification doesn't say which events should be fired when
                // aborting a Document. Blink and WebKit don't fire the load event in this
                // situation; see <https://github.com/whatwg/html/issues/5535>.
                //
                // This check is intentionally after step 9.1 to move readystate to "complete".
                if document.loader().aborted() {
                    return;
                }

                // Step 9.2. If the Document object's browsing context is null, then abort these steps.
                if document.browsing_context().is_none() {
                    return;
                }

                document.scroll_to_the_fragment_while_loading(cx, true);

                // Step 9.4. Set the Document's load timing info's load event start time to the current high resolution time given window.
                update_with_current_instant(&document.navigation_timing.load_event_start);

                // Sanderling: other browsers tell the outer element of an SVG file first.
                // <https://svgwg.org/svg2-draft/interact.html#EventAttributes>
                if let Some(root) = document.GetDocumentElement() &&
                    root.is::<SVGSVGElement>()
                {
                    root.upcast::<EventTarget>().fire_event(cx, atom!("load"));
                }

                // Step 9.5. Fire an event named load at window, with legacy target override flag set.
                let load_event = Event::new(
                    cx,
                    window.upcast(),
                    atom!("load"),
                    EventBubbles::DoesNotBubble,
                    EventCancelable::NotCancelable,
                );
                load_event.set_trusted(true);
                debug!("About to dispatch load for {:?}", document.url());
                window.dispatch_event_with_target_override(cx, &load_event);

                // Step 9.6. Invoke WebDriver BiDi load complete with the Document's browsing context,
                // and a new WebDriver BiDi navigation status whose id is the Document object's during-loading navigation ID
                // for WebDriver BiDi, status is "complete", and url is the Document object's URL.
                // TODO

                // Step 9.7. Set the Document object's during-loading navigation ID for WebDriver BiDi to null.
                // TODO

                // Step 9.8. Set the Document's load timing info's load event end time to the current high resolution time given window.
                update_with_current_instant(&document.navigation_timing.load_event_end);
                recording::moment(Kind::Moment, || "load".into());

                // Step 9.9. Assert: Document's page showing is false.
                // TODO: Adding this assert fails a lot of tests

                // Step 9.10. Set the Document's page showing to true.
                document.page_showing.set(true);

                // Step 9.11. Fire a page transition event named pageshow at window with false.
                let page_show_event = PageTransitionEvent::new(
                    cx,
                    window,
                    atom!("pageshow"),
                    true, // bubbles
                    true, // cancelable
                    false, // persisted
                );
                let page_show_event = page_show_event.upcast::<Event>();
                page_show_event.set_trusted(true);
                window.dispatch_event_with_target_override(cx, page_show_event);

                // Step 9.12. Completely finish loading the Document.
                document.completely_finish_loading();

                // Step 9.13. Queue the navigation timing entry for the Document.
                document.global().performance(cx).queue_navigation_entry();

                // If there was one, the user was there last, and not at the fragment.
                if !document.return_to_scroll_position(cx, true) &&
                    document.target_element.get().is_none() &&
                    window.scroll_offset(cx) == Default::default() &&
                    let Some(fragment) = document.url().fragment()
                {
                    // Scripts may have added it only now.
                    document.scroll_to_the_fragment(cx, fragment);
                }
            }));

        // Step 9.
        // TODO: pending application cache download process tasks.

        // Step 10.
        // TODO: printing steps.

        // Step 11.
        // TODO: ready for post-load tasks.

        // The dom.webxr.sessionavailable pref allows webxr
        // content to immediately begin a session without waiting for a user gesture.
        // TODO: should this only happen on the first document loaded?
        // https://immersive-web.github.io/webxr/#user-intention
        // https://github.com/immersive-web/navigation/issues/10
        #[cfg(feature = "webxr")]
        if pref!(dom_webxr_sessionavailable) && self.window.is_top_level() {
            self.window.Navigator(cx).Xr(cx).dispatch_sessionavailable();
        }
    }

    pub(crate) fn completely_loaded(&self) -> bool {
        self.completely_loaded.get()
    }

    pub(crate) fn start_the_end_loading_phase(&self) {
        if self.is_initial_about_blank() {
            // TODO(47417): Once "creating a new browsing context" properly exists, remove this check
            self.current_the_end_loading_phase
                .set(TheEndLoadingPhase::Done);
        } else {
            self.current_the_end_loading_phase
                .set(TheEndLoadingPhase::ProcessingDeferredScripts);
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#pending-parsing-blocking-script>
    pub(crate) fn set_pending_parsing_blocking_script(
        &self,
        script: &HTMLScriptElement,
        load: Option<ScriptResult>,
    ) {
        assert!(!self.has_pending_parsing_blocking_script());
        *self.pending_parsing_blocking_script.borrow_mut() =
            Some(PendingScript::new_with_load(script, load));
    }

    /// <https://html.spec.whatwg.org/multipage/#pending-parsing-blocking-script>
    pub(crate) fn has_pending_parsing_blocking_script(&self) -> bool {
        self.pending_parsing_blocking_script.borrow().is_some()
    }

    /// Added for Sanderling: whether this script still holds up the parser.
    pub(crate) fn is_waiting_for_script(&self, element: &HTMLScriptElement) -> bool {
        self.pending_parsing_blocking_script
            .borrow()
            .as_ref()
            .is_some_and(|script| &*script.element == element)
    }

    /// <https://html.spec.whatwg.org/multipage/#prepare-a-script> step 22.d.
    pub(crate) fn pending_parsing_blocking_script_loaded(
        &self,
        element: &HTMLScriptElement,
        result: ScriptResult,
        cx: &mut JSContext,
    ) {
        {
            let mut blocking_script = self.pending_parsing_blocking_script.borrow_mut();
            let entry = blocking_script.as_mut().unwrap();
            assert!(&*entry.element == element);
            entry.loaded(result);
        }
        self.process_pending_parsing_blocking_script(cx);
    }

    fn process_pending_parsing_blocking_script(&self, cx: &mut JSContext) {
        if self.has_a_stylesheet_that_is_blocking_scripts() {
            return;
        }
        let pair = self
            .pending_parsing_blocking_script
            .borrow_mut()
            .as_mut()
            .and_then(PendingScript::take_result);
        if let Some((element, result)) = pair {
            *self.pending_parsing_blocking_script.borrow_mut() = None;
            self.get_current_parser()
                .unwrap()
                .resume_with_pending_parsing_blocking_script(cx, &element, result);
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#set-of-scripts-that-will-execute-as-soon-as-possible>
    pub(crate) fn add_asap_script(&self, script: &HTMLScriptElement) {
        self.asap_scripts_set
            .borrow_mut()
            .push(Dom::from_ref(script));
    }

    /// <https://html.spec.whatwg.org/multipage/#the-end> step 5.
    /// <https://html.spec.whatwg.org/multipage/#prepare-a-script> step 22.d.
    pub(crate) fn asap_script_loaded(
        &self,
        cx: &mut JSContext,
        element: &HTMLScriptElement,
        result: ScriptResult,
    ) {
        {
            let mut scripts = self.asap_scripts_set.borrow_mut();
            let idx = scripts
                .iter()
                .position(|entry| &**entry == element)
                .unwrap();
            scripts.swap_remove(idx);
        }
        element.execute(cx, result);
        self.wait_until_asap_scripts_have_executed();
    }

    /// <https://html.spec.whatwg.org/multipage/#list-of-scripts-that-will-execute-in-order-as-soon-as-possible>
    pub(crate) fn push_asap_in_order_script(&self, script: &HTMLScriptElement) {
        self.asap_in_order_scripts_list.push(script);
    }

    /// <https://html.spec.whatwg.org/multipage/#the-end> step 5.
    /// <https://html.spec.whatwg.org/multipage/#prepare-a-script> step> 22.c.
    pub(crate) fn asap_in_order_script_loaded(
        &self,
        cx: &mut JSContext,
        element: &HTMLScriptElement,
        result: ScriptResult,
    ) {
        self.asap_in_order_scripts_list.loaded(element, result);
        while let Some((element, result)) = self
            .asap_in_order_scripts_list
            .take_next_ready_to_be_executed()
        {
            element.execute(cx, result);
        }

        self.wait_until_asap_scripts_have_executed();
    }

    /// <https://html.spec.whatwg.org/multipage/#list-of-scripts-that-will-execute-when-the-document-has-finished-parsing>
    pub(crate) fn add_deferred_script(&self, script: &HTMLScriptElement) {
        self.deferred_scripts.push(script);
    }

    /// <https://html.spec.whatwg.org/multipage/#the-end> step 3.
    /// <https://html.spec.whatwg.org/multipage/#prepare-a-script> step 22.d.
    pub(crate) fn deferred_script_loaded(
        &self,
        cx: &mut JSContext,
        element: &HTMLScriptElement,
        result: ScriptResult,
    ) {
        self.deferred_scripts.loaded(element, result);
        self.process_deferred_scripts(cx);
    }

    /// Step 5 of <https://html.spec.whatwg.org/multipage/#the-end>
    fn process_deferred_scripts(&self, cx: &mut JSContext) {
        if self.current_the_end_loading_phase.get() != TheEndLoadingPhase::ProcessingDeferredScripts
        {
            return;
        }

        // Step 5. While the list of scripts that will execute when the document has finished
        // parsing is not empty:
        // Step 5.1. Spin the event loop until the first script in the list of scripts that will
        // execute when the document has finished parsing has its ready to be parser-executed set to
        // true and the parser's Document has no style sheet that is blocking scripts.
        loop {
            if self.deferred_scripts.is_empty() {
                break;
            }
            if self.has_a_stylesheet_that_is_blocking_scripts() {
                return;
            }
            // Step 5.3. Remove the first script element from the list of scripts that will execute
            // when the document has finished parsing (i.e. shift out the first entry in the list).
            if let Some((element, result)) = self.deferred_scripts.take_next_ready_to_be_executed()
            {
                // Step 5.2. Execute the script element given by the first script in the list of
                // scripts that will execute when the document has finished parsing.
                element.execute(cx, result);
            } else {
                break;
            }
        }

        // If the list of scripts is empty, we can move on to the next step, otherwise we will
        // re-enter this method as the ScriptThread's event loop spins.
        if self.deferred_scripts.is_empty() {
            self.current_the_end_loading_phase
                .set(TheEndLoadingPhase::ProcessingAsSoonAsPossibleScripts);
            self.dispatch_dom_content_loaded();
        }
    }

    /// Step 6 of <https://html.spec.whatwg.org/multipage/#the-end>
    fn dispatch_dom_content_loaded(&self) {
        assert_ne!(
            self.ReadyState(),
            DocumentReadyState::Complete,
            "Complete before DOMContentLoaded?"
        );

        // Step 6. Queue a global task on the DOM manipulation task source given the Document's
        // relevant global object to run the following substeps:
        let document = Trusted::new(self);
        self.owner_global()
            .task_manager()
            .dom_manipulation_task_source()
            .queue(task!(fire_dom_content_loaded_event: move |cx| {
                // Step 6.1. Set the Document's load timing info's DOM content loaded event start time to
                // the current high resolution time given the Document's relevant global object.
                let document = document.root();
                update_with_current_instant(&document.navigation_timing.dom_content_loaded_event_start);
                // Step 6.2. Fire an event named DOMContentLoaded at the Document object, with its bubbles attribute initialized to true.
                recording::moment(Kind::Moment, || "DOMContentLoaded".into());
                document.upcast::<EventTarget>().fire_bubbling_event(cx, atom!("DOMContentLoaded"));
                document.return_to_scroll_position(cx, false);
                document.scroll_to_the_fragment_while_loading(cx, false);
                // Sanderling: content scripts for `document_end`, then those for `document_idle`.
                let window = DomRoot::from_ref(document.window());
                window.run_user_scripts(cx, UserScriptRunAt::DocumentEnd);
                window.run_user_scripts(cx, UserScriptRunAt::DocumentIdle);
                // Step 6.3. Set the Document's load timing info's DOM content loaded event end time to
                // the current high resolution time given the Document's relevant global object.
                update_with_current_instant(&document.navigation_timing.dom_content_loaded_event_end);
                // Step 6.4. Enable the client message queue of the ServiceWorkerContainer object
                // whose associated service worker client is the Document object's relevant settings object.
                if let Some(container) = window
                    .existing_navigator()
                    .and_then(|navigator| navigator.existing_service_worker_container())
                {
                    container.enable_messages();
                }

                // Step 6.5. Invoke WebDriver BiDi DOM content loaded with the Document's browsing context,
                // and a new WebDriver BiDi navigation status whose id is the Document object's during-loading
                // navigation ID for WebDriver BiDi, status is "pending", and url is the Document object's URL.
                // TODO
            }));

        // html parsing has finished - set dom content loaded
        self.interactive_time
            .borrow()
            .maybe_set_tti(InteractiveFlag::DOMContentLoaded);

        self.wait_until_asap_scripts_have_executed();
    }

    fn has_finished_all_asap_scripts(&self) -> bool {
        self.asap_scripts_set.borrow().is_empty() && self.asap_in_order_scripts_list.is_empty()
    }

    /// Step 7 of <https://html.spec.whatwg.org/multipage/#the-end>
    fn wait_until_asap_scripts_have_executed(&self) {
        if self.current_the_end_loading_phase.get() !=
            TheEndLoadingPhase::ProcessingAsSoonAsPossibleScripts
        {
            return;
        }
        // Step 7. Spin the event loop until the set of scripts that will execute as soon as possible
        // and the list of scripts that will execute in order as soon as possible are empty.
        if self.has_finished_all_asap_scripts() {
            let document = Trusted::new(self);
            self.owner_global()
                .task_manager()
                .dom_manipulation_task_source()
                .queue(task!(transition_away_from_asap_scripts: move |cx| {
                    let document = document.root();
                    // Ensure that if this task is fired multiple times, we only progress the
                    // end of loading phase once.
                    if document.current_the_end_loading_phase.get() !=
                        TheEndLoadingPhase::ProcessingAsSoonAsPossibleScripts
                    {
                        return;
                    }
                    // Check again if we still fulfil the goal
                    if !document.has_finished_all_asap_scripts() {
                        return;
                    }
                    document.current_the_end_loading_phase
                        .set(TheEndLoadingPhase::WaitingForLoadEventBlockers);
                    document.wait_until_load_blockers_have_resolved(cx);
                }));
        }
    }

    /// Step 8 of <https://html.spec.whatwg.org/multipage/#the-end>
    pub(crate) fn wait_until_load_blockers_have_resolved(&self, cx: &mut JSContext) {
        if self.current_the_end_loading_phase.get() !=
            TheEndLoadingPhase::WaitingForLoadEventBlockers
        {
            return;
        }
        // Step 8. Spin the event loop until there is nothing that delays the load event in the Document.
        {
            let loader = self.loader.borrow();

            // Servo measures when the top-level content (not iframes) is loaded.
            if self
                .navigation_timing
                .top_level_dom_complete
                .get()
                .is_none() &&
                loader.is_only_blocked_by_iframes()
            {
                update_with_current_instant(&self.navigation_timing.top_level_dom_complete);
            }

            let not_ready_for_load = loader.is_blocked() || loader.events_inhibited();
            if not_ready_for_load {
                return;
            }
        }

        self.current_the_end_loading_phase
            .set(TheEndLoadingPhase::Done);
        self.queue_document_completion(cx);
    }

    /// <https://html.spec.whatwg.org/multipage/#destroy-a-document-and-its-descendants>
    pub(crate) fn destroy_document_and_its_descendants(&self, cx: &mut JSContext) {
        // Step 1. If document is not fully active, then:
        if !self.is_fully_active() {
            // Step 1.1. Let reason be a string from user-agent specific blocking reasons.
            // If none apply, then let reason be "masked".
            // TODO
            // Step 1.2. Make document unsalvageable given document and reason.
            self.salvageable.set(false);
            // Step 1.3. If document's node navigable is a top-level traversable,
            // build not restored reasons for a top-level traversable and its descendants given document's node navigable.
            // TODO
        }
        // TODO(#31973): all of the steps below are implemented synchronously at the moment.
        // They need to become asynchronous later, at which point the counting of
        // numberDestroyed becomes relevant.

        // Step 2. Let childNavigables be document's child navigables.
        // Step 3. Let numberDestroyed be 0.
        // Step 4. For each childNavigable of childNavigables, queue a global task on
        // the navigation and traversal task source given childNavigable's active
        // window to perform the following steps:
        // Step 4.1. Let incrementDestroyed be an algorithm step which increments numberDestroyed.
        // Step 4.2. Destroy a document and its descendants given childNavigable's active document and incrementDestroyed.
        // Step 5. Wait until numberDestroyed equals childNavigable's size.
        for exited_iframe in self.iframes().iter() {
            debug!("Destroying nested iframe document");
            exited_iframe.destroy_document_and_its_descendants(cx);
        }
        // Step 6. Queue a global task on the navigation and traversal task source
        // given document's relevant global object to perform the following steps:
        // TODO
        // Step 6.1. Destroy document.
        self.destroy(cx);
        // Step 6.2. If afterAllDestruction was given, then run it.
        // TODO
    }

    /// <https://html.spec.whatwg.org/multipage/#destroy-a-document>
    pub(crate) fn destroy(&self, cx: &mut JSContext) {
        let exited_window = self.window();
        self.is_destroyed.set(true);
        let streams: Vec<_> = self
            .html_streams
            .borrow()
            .iter()
            .filter_map(WeakRef::root)
            .collect();
        for stream in streams {
            stream.destroy(cx);
        }
        // Step 2. Abort document.
        self.abort(cx, AbortReason::Destroy);
        // Step 3. Set document's salvageable state to false.
        self.salvageable.set(false);
        // Step 4. Let ports be the list of MessagePorts whose relevant
        // global object's associated Document is document.
        // TODO

        // Step 5. For each port in ports, disentangle port.
        // TODO

        // Step 6. Run any unloading document cleanup steps for document that
        // are defined by this specification and other applicable specifications.
        self.unloading_cleanup_steps(cx);

        // Step 7. Remove any tasks whose document is document from any task queue
        // (without running those tasks).
        exited_window
            .as_global_scope()
            .task_manager()
            .cancel_all_tasks_and_ignore_future_tasks();

        // Step 8. Set document's browsing context to null.
        exited_window.discard_browsing_context();

        // Step 9. Set document's node navigable's active session history entry's
        // document state's document to null.
        // TODO

        // Step 10. Remove document from the owner set of each WorkerGlobalScope
        // object whose set contains document.
        exited_window
            .as_global_scope()
            .disable_owned_worker_animation_frame_providers();

        // Step 11. For each workletGlobalScope in document's worklet global scopes,
        // terminate workletGlobalScope.
        // TODO

        // This is not a specification step but needs to be done in order to ensure proper
        // garbage collection of this global scope.
        exited_window.as_global_scope().tear_down();
    }

    /// <https://html.spec.whatwg.org/multipage/#active-parser>
    fn active_parser(&self) -> Option<DomRoot<ServoParser>> {
        // > A Document is said to have an active parser if it is associated with
        // > an HTML parser or an XML parser that has not yet been stopped or aborted.
        self.get_current_parser()
            .filter(|parser| !(parser.has_stopped() || parser.has_aborted()))
    }

    /// <https://html.spec.whatwg.org/multipage/#abort-a-document>
    pub(crate) fn abort(&self, cx: &mut JSContext, reason: AbortReason) {
        // We need to inhibit the loader before anything else and prevent any further movement
        // through "the-end" loading phases.
        self.loader.borrow_mut().abort();
        self.current_the_end_loading_phase
            .set(TheEndLoadingPhase::Done);

        // Step 1. Assert: this is running as part of a task queued on document's relevant agent's event loop.
        // TODO

        // Step 2. Cancel any instances of the fetch algorithm in the context of document,
        // discarding any tasks queued for them, and discarding any further data received
        // from the network for them. If this resulted in any instances of the fetch algorithm
        // being canceled or any queued tasks or any network data getting discarded,
        // then make document unsalvageable given document and "fetch".
        self.script_blocking_stylesheet_set.borrow_mut().clear();
        *self.pending_parsing_blocking_script.borrow_mut() = None;
        *self.asap_scripts_set.borrow_mut() = vec![];
        self.asap_in_order_scripts_list.clear();
        self.deferred_scripts.clear();

        // Sanderling: also what is missing of the page itself.
        ScriptThread::abort_page_fetch(self.window.pipeline_id());

        let global = self.window.as_global_scope();
        let loads_cancelled = global.fetch_group_mut().terminate(global);
        let event_sources_canceled = global.close_event_sources();

        if loads_cancelled || event_sources_canceled {
            // If any loads were canceled.
            self.salvageable.set(false);
        };

        // Also Step 2.
        // Note: the spec says to discard any tasks queued for fetch.
        // This cancels all tasks on the networking task source, which might be too broad.
        // See https://github.com/whatwg/html/issues/3837
        self.owner_global()
            .task_manager()
            .cancel_pending_tasks_for_source(TaskSourceName::Networking);

        // Step 3. If document's during-loading navigation ID for WebDriver BiDi is non-null, then:
        // TODO

        // Step 4. If document has an active parser, then:
        if let Some(parser) = self.active_parser() {
            // Step 4.1. Set document's active parser was aborted to true.
            self.active_parser_was_aborted.set(true);
            // Step 4.2. Abort that parser.
            parser.abort(cx, reason);
            // Step 4.3. Make document unsalvageable given document and "parser-aborted".
            self.salvageable.set(false);
        } else if self.ready_state.get() != DocumentReadyState::Complete {
            // See <https://github.com/whatwg/html/issues/5535>.
            // All browsers set the document readiness to "complete" when aborting, even though
            // it isn't specified. In addition, WPT tests depend on this happening.
            let document = Trusted::new(self);
            self.owner_global()
                .task_manager()
                .dom_manipulation_task_source()
                .queue(task!(fire_complete: move |cx| {
                    let document = document.root();
                    if document.is_fully_active() {
                        document.update_the_current_document_readiness(cx, DocumentReadyState::Complete)
                    }
                }));
        }

        self.window()
            .allow_layout_if_necessary(cx, PerformReflow::No);
    }

    /// <https://html.spec.whatwg.org/multipage/#abort-a-document-and-its-descendants>
    pub(crate) fn abort_a_document_and_its_descendants(
        &self,
        cx: &mut JSContext,
        reason: AbortReason,
    ) {
        // Step 1. Assert: this is running as part of a task queued on document's relevant agent's event loop.
        // TODO

        // Step 2. Let descendantNavigables be document's descendant navigables.
        // Step 3. For each descendantNavigable of descendantNavigables,
        // queue a global task on the navigation and traversal task source given
        // descendantNavigable's active window to perform the following steps:
        for iframe in self.iframes().iter() {
            if let Some(descendant_document) = iframe.GetContentDocument() {
                let trusted_descendant_document = Trusted::new(&*descendant_document);
                let document = Trusted::new(self);
                descendant_document
                    .owner_global()
                    .task_manager()
                    .navigation_and_traversal_task_source()
                    .queue(task!(abort_iframe_document: move |cx| {
                        let descendant_document = trusted_descendant_document.root();
                        // Step 3.1. Abort descendantNavigable's active document.
                        descendant_document.abort(cx, reason);
                        // Step 3.2. If descendantNavigable's active document's salvageable is false, then set document's salvageable to false.
                        if !descendant_document.salvageable.get() {
                            document.root().salvageable.set(false);
                        }
                    }));
            }
        }

        // Step 4. Abort document.
        self.abort(cx, reason);
    }

    pub(crate) fn notify_constellation_that_load_finished(&self, aborted: bool) {
        self.window()
            .send_to_constellation(ScriptToConstellationMessage::LoadFinished {
                aborted,
                initial_about_blank: self.is_initial_about_blank.get(),
            });
    }

    pub(crate) fn set_current_parser(&self, script: Option<&ServoParser>, reason: SetParserReason) {
        trace!(
            "{} parser for {:?} due to {:?}",
            if script.is_some() {
                "setting"
            } else {
                "clearing"
            },
            self.url(),
            reason
        );
        self.current_parser.set(script);
    }

    pub(crate) fn get_current_parser(&self) -> Option<DomRoot<ServoParser>> {
        self.current_parser.get()
    }

    pub(crate) fn get_current_parser_line(&self) -> u32 {
        self.get_current_parser()
            .map(|parser| parser.get_current_line())
            .unwrap_or(0)
    }

    /// <https://html.spec.whatwg.org/multipage/#concept-document-ancestor-origins-list>
    pub(crate) fn set_ancestor_origins_list(&self, ancestor_origins_list: &DOMStringList) {
        self.ancestor_origins_list.set(Some(ancestor_origins_list));
    }

    /// <https://html.spec.whatwg.org/multipage/#concept-document-ancestor-origins-list>
    pub(crate) fn ancestor_origins_list(&self) -> Option<DomRoot<DOMStringList>> {
        self.ancestor_origins_list.get()
    }

    /// <https://html.spec.whatwg.org/multipage/#concept-document-internal-ancestor-origin-objects-list>
    pub(crate) fn set_internal_ancestor_origin_objects_list(
        &self,
        internal_ancestor_origin_objects_list: Vec<ImmutableOrigin>,
    ) {
        // Added for Sanderling: pages in frames that are in other processes ask the browser for this.
        self.window().send_to_constellation(
            ScriptToConstellationMessage::DocumentOriginDetails(
                self.origin().snapshot(),
                internal_ancestor_origin_objects_list.clone(),
            ),
        );
        *self.internal_ancestor_origin_objects_list.borrow_mut() =
            Some(internal_ancestor_origin_objects_list);
    }

    /// <https://html.spec.whatwg.org/multipage/#concept-document-internal-ancestor-origin-objects-list>
    pub(crate) fn internal_ancestor_origin_objects_list(
        &self,
    ) -> Ref<'_, Option<Vec<ImmutableOrigin>>> {
        self.internal_ancestor_origin_objects_list.borrow()
    }

    /// Added for Sanderling: the user has typed or chosen something, so this page is not dropped
    /// from the history after a while.
    pub(crate) fn note_edit(&self) {
        if !self.is_edited.replace(true) && !self.window_detached() {
            let _ = (self.window.as_global_scope().script_to_constellation_chan())
                .send(ScriptToConstellationMessage::EditedByUser);
        }
    }

    pub(crate) fn set_scroll_to(&self, position: Option<(f32, f32)>) {
        self.scroll_to.set(position);
    }

    /// Added for Sanderling: scrolls to where the user has left this page, unless they or a script
    /// have scrolled already. Before the page is loaded, it does that only if it is long enough.
    fn return_to_scroll_position(&self, cx: &mut JSContext, is_loaded: bool) -> bool {
        let Some((x, y)) = self.scroll_to.get() else {
            return false;
        };
        let window = DomRoot::from_ref(self.window());
        let is_moved = window.scroll_offset(cx) != Default::default();
        if !is_moved && !is_loaded {
            let bottom = y + window.viewport_details().size.height;
            if (window.scrolling_area_query(cx, None).size.height as f32) < bottom.floor() {
                return false;
            }
        }
        self.scroll_to.set(None);
        if !is_moved {
            window.scroll(cx, x, y, ScrollBehavior::Instant);
        }
        true
    }

    /// Added for Sanderling.
    pub(crate) fn set_parent_place(&self, place: Option<FramePlace>) {
        *self.parent_place.borrow_mut() = place;
    }

    /// Added for Sanderling: whether this is the first time that the page asks for a key system.
    pub(crate) fn note_key_systems(&self) -> bool {
        !self.has_asked_for_keys.replace(true)
    }

    /// Added for Sanderling: whether this is the first film of the page that needs a key.
    pub(crate) fn note_protected_film(&self) -> bool {
        !self.has_protected_film.replace(true)
    }

    /// Added for Sanderling: `header` is the page's `Permissions-Policy`.
    pub(crate) fn set_features(
        &self,
        features: Option<FrameFeatures>,
        is_in_frame: bool,
        header: &str,
    ) {
        // The frame always says. If it did not, this would be one without any rights.
        *self.frame_features.borrow_mut() = is_in_frame.then(|| features.unwrap_or_default());
        *self.declared_features.borrow_mut() =
            DeclaredFeatures::parse(header, self.origin().immutable());
    }

    /// Added for Sanderling: whether the pages around this one, and its own header, let it use this.
    /// The user has a say too.
    pub(crate) fn allows(&self, feature: FrameFeature) -> bool {
        frame_features::is_allowed(
            feature,
            self.origin().immutable(),
            self.frame_features.borrow().as_ref(),
            &self.declared_features.borrow(),
        )
    }

    /// Added for Sanderling: for a frame in this page with this `allow` and the origin of its `src`.
    pub(crate) fn features_for_frame(
        &self,
        allow: &str,
        source: &ImmutableOrigin,
    ) -> FrameFeatures {
        FrameFeatures::for_frame(
            allow,
            source,
            self.origin().immutable(),
            self.frame_features.borrow().as_ref(),
            &self.declared_features.borrow(),
        )
    }

    pub(crate) fn set_privacy_control(&self, is_on: bool) {
        self.privacy_control.set(is_on);
    }

    /// Added for Sanderling: whether this page sends Global Privacy Control.
    pub(crate) fn privacy_control(&self) -> bool {
        self.privacy_control.get()
    }

    /// Added for Sanderling: where this page is, which decides about its cookies.
    pub(crate) fn frame_place(&self) -> FramePlace {
        FramePlace::of_page(self.origin().immutable(), self.parent_place.borrow().as_ref())
    }

    /// A reference to the [`IFrameCollection`] of this [`Document`], holding information about
    /// `<iframe>`s found within it.
    pub(crate) fn iframes(&self) -> &IFrameCollection {
        &self.iframes
    }

    pub(crate) fn set_navigation_start(&self, navigation_start: CrossProcessInstant) {
        self.navigation_timing
            .navigation_start
            .set(Some(navigation_start));
        self.interactive_time
            .borrow_mut()
            .set_navigation_start(navigation_start);
    }

    pub(crate) fn get_interactive_metrics(&self) -> Ref<'_, ProgressiveWebMetrics> {
        self.interactive_time.borrow()
    }

    pub(crate) fn has_recorded_tti_metric(&self) -> bool {
        self.get_interactive_metrics().get_tti().is_some()
    }

    pub(crate) fn start_tti(&self) {
        if self.get_interactive_metrics().needs_tti() {
            self.tti_window.borrow_mut().start_window();
        }
    }

    /// check tti for this document
    /// if it's been 10s since this doc encountered a task over 50ms, then we consider the
    /// main thread available and try to set tti
    pub(crate) fn record_tti_if_necessary(&self) {
        if self.has_recorded_tti_metric() {
            return;
        }
        if self.tti_window.borrow().needs_check() {
            self.get_interactive_metrics()
                .maybe_set_tti(InteractiveFlag::TimeToInteractive(
                    self.tti_window.borrow().get_start(),
                ));
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#cookie-averse-document-object>
    pub(crate) fn is_cookie_averse(&self) -> bool {
        !self.has_browsing_context || !url_has_network_scheme(&self.url())
    }

    pub(crate) fn custom_element_registry(&self) -> Option<DomRoot<CustomElementRegistry>> {
        self.document_or_shadow_root.custom_element_registry()
    }

    pub(crate) fn set_custom_element_registry(&self, registry: &CustomElementRegistry) {
        self.document_or_shadow_root
            .set_custom_element_registry(Some(registry));
    }

    /// Sanderling: the same for scripts. Windows make theirs when it is first asked for.
    pub(crate) fn registry_for_script(
        &self,
        cx: &mut JSContext,
    ) -> Option<DomRoot<CustomElementRegistry>> {
        if self.has_browsing_context && *self.window.Document() == *self {
            return Some(self.window.CustomElements(cx));
        }
        self.custom_element_registry()
    }

    /// Sanderling: whether the effective global registry is not null, for scripts.
    pub(crate) fn has_global_registry(&self) -> bool {
        match self.custom_element_registry() {
            Some(registry) => !registry.is_scoped(),
            None => self.has_browsing_context,
        }
    }

    /// Sanderling: what new elements and shadow roots in this get.
    pub(crate) fn registry_state(&self) -> RegistryState {
        match self.custom_element_registry() {
            Some(registry) if registry.is_scoped() => RegistryState::Scoped(registry),
            _ => RegistryState::OfDocument,
        }
    }

    /// Sanderling: reads the option `customElementRegistry` of the methods that take one. The
    /// outer `Option` is None if it is not given.
    pub(crate) fn registry_from_option(
        &self,
        registry: &Option<Option<Dom<CustomElementRegistry>>>,
    ) -> Fallible<Option<RegistryState>> {
        match registry {
            None => Ok(None),
            Some(None) => Ok(Some(RegistryState::Null { kept: false })),
            Some(Some(registry)) if registry.is_scoped() => {
                Ok(Some(RegistryState::Scoped(registry.as_rooted())))
            },
            Some(Some(registry))
                if self
                    .custom_element_registry()
                    .is_some_and(|own| *own == **registry) =>
            {
                Ok(Some(RegistryState::OfDocument))
            },
            _ => Err(Error::NotSupported(Some(
                "The customElementRegistry is neither scoped nor that of the document".into(),
            ))),
        }
    }

    /// <https://dom.spec.whatwg.org/#effective-global-custom-element-registry>
    pub(crate) fn effective_global_custom_element_registry(
        &self,
    ) -> Option<DomRoot<CustomElementRegistry>> {
        // Step 1. If document's custom element registry is a global custom element
        // registry, then return document's custom element registry..
        let document_custom_element_registry = self.custom_element_registry();
        if CustomElementRegistry::is_a_global_element_registry(
            document_custom_element_registry.as_deref(),
        ) {
            return document_custom_element_registry;
        }
        // Step 2. Return null.
        None
    }

    /// Cleans up any active promises
    /// <https://github.com/servo/servo/issues/15318>
    pub(crate) fn teardown_custom_element_registry(&self) {
        if let Some(custom_elements) = self.custom_element_registry() {
            custom_elements.teardown();
        }
    }

    pub(crate) fn increment_throw_on_dynamic_markup_insertion_counter(&self) {
        let counter = self.throw_on_dynamic_markup_insertion_counter.get();
        self.throw_on_dynamic_markup_insertion_counter
            .set(counter + 1);
    }

    pub(crate) fn decrement_throw_on_dynamic_markup_insertion_counter(&self) {
        let counter = self.throw_on_dynamic_markup_insertion_counter.get();
        self.throw_on_dynamic_markup_insertion_counter
            .set(counter - 1);
    }

    pub(crate) fn react_to_environment_changes(&self, cx: &JSContext) {
        for image in self.responsive_images.borrow().iter() {
            image.react_to_environment_changes(cx);
        }
    }

    pub(crate) fn register_responsive_image(&self, img: &HTMLImageElement) {
        self.responsive_images.borrow_mut().push(Dom::from_ref(img));
    }

    pub(crate) fn unregister_responsive_image(&self, img: &HTMLImageElement) {
        let index = self
            .responsive_images
            .borrow()
            .iter()
            .position(|x| **x == *img);
        if let Some(i) = index {
            self.responsive_images.borrow_mut().remove(i);
        }
    }

    pub(crate) fn register_media_controls(&self, id: &str, controls: &ShadowRoot) {
        let did_have_these_media_controls = self
            .media_controls
            .borrow_mut()
            .insert(id.to_string(), Dom::from_ref(controls))
            .is_some();
        debug_assert!(
            !did_have_these_media_controls,
            "Trying to register known media controls"
        );
    }

    pub(crate) fn unregister_media_controls(&self, id: &str) {
        let did_have_these_media_controls = self.media_controls.borrow_mut().remove(id).is_some();
        debug_assert!(
            did_have_these_media_controls,
            "Trying to unregister unknown media controls"
        );
    }

    /// Sanderling: the next frame has to wait for the new contents of this image.
    pub(crate) fn add_inline_svg_being_drawn(&self, image: ImageKey) {
        self.inline_svgs_being_drawn.borrow_mut().push(image);
    }

    /// Sanderling: an inline `<svg>` has a new image, and nothing else may have changed.
    pub(crate) fn set_has_redrawn_inline_svg(&self, value: bool) {
        self.has_redrawn_inline_svg.set(value);
    }

    pub(crate) fn is_destroyed(&self) -> bool {
        self.is_destroyed.get()
    }

    pub(crate) fn add_html_stream(&self, parser: &HTMLStreamParser) {
        let mut streams = self.html_streams.borrow_mut();
        streams.retain_alive();
        streams.push(WeakRef::new(parser));
    }

    pub(crate) fn remove_html_stream(&self, parser: &HTMLStreamParser) {
        self.html_streams
            .borrow_mut()
            .retain(|other| other.root().is_some_and(|other| *other != *parser));
    }

    pub(crate) fn add_finished_svg_script(&self, script: &SVGScriptElement) {
        self.finished_svg_scripts
            .borrow_mut()
            .push(Dom::from_ref(script));
    }

    pub(crate) fn take_finished_svg_scripts(&self) -> Vec<DomRoot<SVGScriptElement>> {
        let scripts = self.finished_svg_scripts.take();
        scripts.iter().map(|script| script.as_rooted()).collect()
    }

    /// Sanderling: these inline `<svg>` elements have changed, and only have to be drawn for the
    /// next frame.
    pub(crate) fn draw_inline_svgs_later(&self, svgs: Vec<DomRoot<SVGSVGElement>>) {
        let mut undrawn = self.undrawn_inline_svgs.borrow_mut();
        for svg in svgs {
            if !svg.is_undrawn().replace(true) {
                undrawn.push(svg.as_traced());
            }
        }
    }

    /// Sanderling: those that are still in this document. If others come back, layout asks for them
    /// again.
    pub(crate) fn take_undrawn_inline_svgs(&self) -> Vec<DomRoot<SVGSVGElement>> {
        let undrawn = self.undrawn_inline_svgs.take();
        undrawn
            .iter()
            .inspect(|svg| svg.is_undrawn().set(false))
            .filter(|svg| svg.is_still_in(self))
            .map(|svg| svg.as_rooted())
            .collect()
    }

    pub(crate) fn add_sized_inline_svg(&self, svg: &SVGSVGElement) {
        self.sized_inline_svgs
            .borrow_mut()
            .push(Dom::from_ref(svg));
    }

    /// Sanderling: those whose box has another size now than when they were drawn.
    pub(crate) fn resized_inline_svgs(&self) -> Vec<DomRoot<SVGSVGElement>> {
        if self.sized_inline_svgs.borrow().is_empty() {
            return Vec::new();
        }
        self.sized_inline_svgs.borrow_mut().retain(|svg| {
            let is_there = svg.is_still_in(self);
            if !is_there {
                svg.forget_drawn_size();
            }
            is_there
        });
        self.sized_inline_svgs
            .borrow()
            .iter()
            .filter(|svg| svg.has_another_size())
            .map(|svg| svg.as_rooted())
            .collect()
    }

    pub(crate) fn mark_canvas_as_dirty(&self, canvas: &Dom<HTMLCanvasElement>) {
        canvas.drawn();
        let mut dirty_canvases = self.dirty_canvases.borrow_mut();
        if dirty_canvases
            .iter()
            .any(|dirty_canvas| dirty_canvas == canvas)
        {
            return;
        }
        dirty_canvases.push(canvas.clone());
    }

    /// Whether or not this [`Document`] needs a rendering update, due to changed
    /// contents or pending events. This is used to decide whether or not to schedule
    /// a call to the "update the rendering" algorithm.
    pub(crate) fn needs_rendering_update(&self, no_gc: &NoGC) -> bool {
        if !self.is_fully_active() {
            return false;
        }
        if !self.window().layout_blocked() &&
            (!self.undrawn_inline_svgs.borrow().is_empty() ||
                !self.restyle_reason(no_gc).is_empty() ||
                self.window().layout().needs_new_display_list() ||
                self.window().layout().has_pending_layout_damage() ||
                self.window().layout().needs_accessibility_update())
        {
            return true;
        }
        if !self.rendering_update_reasons.get().is_empty() {
            return true;
        }
        if self.event_handler.has_pending_input_events() {
            return true;
        }
        if self.has_pending_scroll_events() || self.has_snap_events() {
            return true;
        }
        if self.time_until_next_scroll_step() == Some(Duration::ZERO) {
            return true;
        }
        if self.overlay_handler().has_pending_fullscreen_events() {
            return true;
        }
        if self.window().has_unhandled_resize_event() {
            return true;
        }
        if self.has_pending_animated_image_update.get() ||
            self.has_redrawn_inline_svg.get() ||
            !self.dirty_canvases.borrow().is_empty()
        {
            return true;
        }
        if self.window().has_pending_media_query_evaluation() {
            return true;
        }
        if !self.window().layout_blocked() && self.focus_handler.can_flush_autofocus_candidates() {
            return true;
        }
        if self
            .selection()
            .is_some_and(|selection| selection.visible_selection_dirty())
        {
            return true;
        }

        false
    }

    /// <https://www.w3.org/TR/paint-timing/#mark-paint-timing>
    pub(crate) fn mark_paint_timing(&self) {
        // Step 2. Let paintTimingInfo be a new paint timing info, whose
        // rendering update end time is the current high resolution time given
        // document's relevant global object.
        self.paint_timing_info.set(PaintTimingInfo::now());
    }

    /// <https://www.w3.org/TR/paint-timing/#paint-timing-info>
    pub(crate) fn paint_timing_info(&self) -> PaintTimingInfo {
        self.paint_timing_info.get()
    }

    /// An implementation of step 21, 22 from
    /// <https://html.spec.whatwg.org/multipage/#update-the-rendering>:
    ///
    /// Returns the set of reflow phases run as a [`ReflowPhasesRun`].
    pub(crate) fn update_the_rendering(
        &self,
        cx: &mut JSContext,
    ) -> (ReflowPhasesRun, ReflowStatistics) {
        assert!(!self.is_render_blocked());
        // Step 21. For each doc of docs, mark paint timing for doc.
        self.mark_paint_timing();

        // Step 22: For each doc of docs, update the rendering or user interface of
        // doc and its node navigable to reflect the current state.
        let mut phases = ReflowPhasesRun::empty();
        if self.has_pending_animated_image_update.get() {
            self.animation_manager.update_active_image_animation_frames(
                &self.window,
                self.current_animation_timeline_value(),
            );
            self.has_pending_animated_image_update.set(false);
            phases.insert(ReflowPhasesRun::UpdatedImageData);
        }

        self.current_rendering_epoch
            .set(self.current_rendering_epoch.get().next());
        let current_rendering_epoch = self.current_rendering_epoch.get();

        // All dirty canvases are flushed before updating the rendering.
        let image_keys: Vec<_> = self
            .dirty_canvases
            .borrow_mut()
            .drain(..)
            .filter_map(|canvas| canvas.update_rendering(current_rendering_epoch))
            .collect();

        // The renderer should wait to display the frame until all canvas images are
        // uploaded. This allows canvas image uploading to happen asynchronously.
        let pipeline_id = self.window().pipeline_id();
        if !image_keys.is_empty() {
            phases.insert(ReflowPhasesRun::UpdatedImageData);
            self.waiting_on_canvas_image_updates.set(true);
            self.window().paint_api().delay_new_frame_for_canvas(
                self.webview_id(),
                self.window().pipeline_id(),
                current_rendering_epoch,
                image_keys,
            );
        }

        let step = Step::new("layout");
        let (reflow_phases, statistics) = self.window().reflow(cx, ReflowGoal::UpdateTheRendering);
        drop(step);
        let mut phases = phases.union(reflow_phases);

        // Added for Sanderling: what follows scrolling can only be told where it is now. This
        // happens once, as the values may move things again.
        // <https://drafts.csswg.org/scroll-animations-1/#html-processing-model>
        let now = self.current_animation_timeline_value();
        if self
            .animation_manager
            .update_progress_timelines(cx.no_gc(), &self.window, now)
        {
            self.animation_manager
                .update_for_new_timeline_value(&self.window, now);
            let (reflow_phases, _) = self.window().reflow(cx, ReflowGoal::UpdateTheRendering);
            phases = phases.union(reflow_phases);
            if self.animation_manager.has_events() {
                self.add_rendering_update_reason(RenderingUpdateReason::AnimationsChanged);
            }
        }

        if self.has_redrawn_inline_svg.take() {
            phases.insert(ReflowPhasesRun::UpdatedImageData);
        }
        let drawings = self.inline_svgs_being_drawn.take();
        if !drawings.is_empty() {
            phases.insert(ReflowPhasesRun::UpdatedImageData);
            self.waiting_on_canvas_image_updates.set(true);
            self.window().paint_api().delay_new_frame_for_canvas(
                self.webview_id(),
                pipeline_id,
                current_rendering_epoch,
                drawings,
            );
        }

        self.window().paint_api().update_epoch(
            self.webview_id(),
            pipeline_id,
            current_rendering_epoch,
        );
        // Added for Sanderling.
        self.window().report_visible_area(cx.no_gc());

        (phases, statistics)
    }

    pub(crate) fn handle_no_longer_waiting_on_asynchronous_image_updates(&self) {
        self.waiting_on_canvas_image_updates.set(false);
    }

    pub(crate) fn waiting_on_canvas_image_updates(&self) -> bool {
        self.waiting_on_canvas_image_updates.get()
    }

    /// From <https://drafts.csswg.org/css-font-loading/#fontfaceset-pending-on-the-environment>:
    ///
    /// > A FontFaceSet is pending on the environment if any of the following are true:
    /// >  - the document is still loading
    /// >  - the document has pending stylesheet requests
    /// >  - the document has pending layout operations which might cause the user agent to request
    /// >    a font, or which depend on recently-loaded fonts
    ///
    /// Returns true if the promise was fulfilled.
    pub(crate) fn maybe_fulfill_font_ready_promise(&self, cx: &mut JSContext) -> bool {
        if !self.is_fully_active() {
            return false;
        }

        let fonts = self.Fonts(cx);
        if !fonts.waiting_to_fullfill_promise() {
            return false;
        }
        if self.window().font_context().web_fonts_still_loading() != 0 {
            return false;
        }
        if self.ReadyState() != DocumentReadyState::Complete {
            return false;
        }
        if !self.restyle_reason(cx.no_gc()).is_empty() {
            return false;
        }
        // Sanderling: do not fulfill `fonts.ready` while box/fragment tree layout is deferred,
        // since layout may discover text that triggers web font loads.
        if self.window().layout().has_pending_layout_damage() {
            return false;
        }
        if !self.rendering_update_reasons.get().is_empty() {
            return false;
        }

        let result = fonts.fulfill_ready_promise_if_needed(cx);

        // Add a rendering update after the `fonts.ready` promise is fulfilled just for
        // the sake of taking screenshots. This has the effect of delaying screenshots
        // until layout has taken a shot at updating the rendering.
        if result {
            self.add_rendering_update_reason(RenderingUpdateReason::FontReadyPromiseFulfilled);
        }

        result
    }

    pub(crate) fn id_map(&self) -> &TreeOrderedIndexMap {
        &self.id_map
    }

    /// <https://drafts.csswg.org/resize-observer/#lifetime>
    pub(crate) fn add_resize_observer(&self, no_gc: &NoGC, resize_observer: &ResizeObserver) {
        let mut resize_observers = self.resize_observers.safe_borrow_mut(no_gc);
        let mut insertion_index = None;
        for (index, existing_resize_observer) in resize_observers.iter().enumerate() {
            if &**existing_resize_observer == resize_observer {
                return;
            }
            if existing_resize_observer.created_after(resize_observer) {
                insertion_index = Some(index);
                break;
            }
        }

        match insertion_index {
            Some(index) => resize_observers.insert(index, Dom::from_ref(resize_observer)),
            None => resize_observers.push(Dom::from_ref(resize_observer)),
        }
    }

    pub(crate) fn remove_resize_observer(&self, no_gc: &NoGC, resize_observer: &ResizeObserver) {
        self.resize_observers
            .safe_borrow_mut(no_gc)
            .retain(|existing_resize_observer| &**existing_resize_observer != resize_observer);
    }

    /// <https://drafts.csswg.org/resize-observer/#gather-active-observations-h>
    /// <https://drafts.csswg.org/resize-observer/#has-active-resize-observations>
    pub(crate) fn gather_active_resize_observations_at_depth(
        &self,
        cx: &mut JSContext,
        depth: &ResizeObservationDepth,
    ) -> bool {
        // This does not trigger a creation of ResizeObservers, so we can take a simple borrow.
        let mut has_active_resize_observations = false;
        for observer in self.resize_observers.borrow().iter() {
            observer.gather_active_resize_observations_at_depth(
                cx,
                depth,
                &mut has_active_resize_observations,
            );
        }
        has_active_resize_observations
    }

    /// Step 16 from
    /// <https://html.spec.whatwg.org/multipage/#update-the-rendering>
    pub(crate) fn run_the_resize_observer_steps(&self, cx: &mut JSContext) {
        // Not specified, but allows us to skip work when it isn't necessary.
        if self.resize_observers.borrow().is_empty() {
            return;
        }

        // Step 16.1. Let resizeObserverDepth be 0.
        let mut resize_observer_depth = Default::default();
        // Step 16.2. While true:
        loop {
            // Step 16.2.1. Recalculate styles and update layout for doc.
            self.window()
                .reflow_for_non_flushing_update_the_rendering_queries(cx);

            // Step 16.2.2. Let hadInitialVisibleContentVisibilityDetermination be false.
            // Step 16.2.3. For each element element with 'auto' used value of 'content-visibility':
            // Step 16.2.4. If hadInitialVisibleContentVisibilityDetermination is true, then continue.
            // TODO: Implement content-visibility

            // Step 16.2.5. Gather active resize observations at depth resizeObserverDepth for doc.
            let has_active_resize_observers =
                self.gather_active_resize_observations_at_depth(cx, &resize_observer_depth);
            // Step 16.2.6. If doc has active resize observations:
            if has_active_resize_observers {
                // Step 16.2.6.1. Set resizeObserverDepth to the result of broadcasting active resize
                // observations given doc.
                resize_observer_depth = self.broadcast_active_resize_observations(cx);
                continue;
            }
            // Step 16.2.7. Otherwise, break.
            break;
        }

        // Step 16.3. If doc has skipped resize observations, then deliver resize loop error given
        // doc.
        if self.has_skipped_resize_observations() {
            self.deliver_resize_loop_error_notification(cx);
            // Ensure that another turn of the event loop occurs to process
            // the skipped observations.
            self.add_rendering_update_reason(
                RenderingUpdateReason::ResizeObserverStartedObservingTarget,
            );
        }
    }

    /// <https://drafts.csswg.org/resize-observer/#broadcast-active-resize-observations>
    pub(crate) fn broadcast_active_resize_observations(
        &self,
        cx: &mut JSContext,
    ) -> ResizeObservationDepth {
        // As the interior of the loop can trigger creation of new ResizeObservers (which mutably borrows `resize_observers`, we have to clone the fields.
        let mut shallowest = ResizeObservationDepth::max();
        rooted_vec!(let observers <- self.resize_observers.borrow().iter().cloned());
        for observer in &*observers {
            observer.broadcast_active_resize_observations(cx, &mut shallowest);
        }
        shallowest
    }

    /// <https://drafts.csswg.org/resize-observer/#has-skipped-observations-h>
    pub(crate) fn has_skipped_resize_observations(&self) -> bool {
        self.resize_observers
            .borrow()
            .iter()
            .any(|observer| observer.has_skipped_resize_observations())
    }

    /// <https://drafts.csswg.org/resize-observer/#deliver-resize-loop-error-notification>
    pub(crate) fn deliver_resize_loop_error_notification(&self, cx: &mut JSContext) {
        let error_info: ErrorInfo = crate::dom::bindings::error::ErrorInfo {
            message: "ResizeObserver loop completed with undelivered notifications.".to_string(),
            ..Default::default()
        };
        self.window
            .as_global_scope()
            .report_an_error(cx, error_info, HandleValue::null());
    }

    pub(crate) fn status_code(&self) -> Option<u16> {
        self.status_code
    }

    /// <https://html.spec.whatwg.org/multipage/#encoding-parsing-a-url>
    pub(crate) fn encoding_parse_a_url(&self, url: &str) -> Result<ServoUrl, url::ParseError> {
        // Step 4. Let baseURL be environment's base URL, if environment is a Document object;
        // otherwise environment's API base URL.
        self.encoding_parse_a_url_with_base(url, &self.base_url())
    }

    /// <https://html.spec.whatwg.org/multipage/#encoding-parsing-a-url>
    ///
    /// Like [`Self::encoding_parse_a_url`], but resolves relative to the given base URL
    /// instead of the document's current one. This is for callers that must use the
    /// document's base URL from an earlier point in time.
    pub(crate) fn encoding_parse_a_url_with_base(
        &self,
        url: &str,
        base_url: &ServoUrl,
    ) -> Result<ServoUrl, url::ParseError> {
        // NOTE: This algorithm is defined for both Document and environment settings objects.
        // This implementation is only for documents.

        // Step 1. Let encoding be UTF-8.
        // Step 2. If environment is a Document object, then set encoding to environment's character encoding.
        let encoding = self.encoding.get();

        // Step 3. Otherwise, if environment's relevant global object is a Window object, set encoding to environment's
        // relevant global object's associated Document's character encoding.

        // Step 5. Return the result of applying the URL parser to url, with baseURL and encoding.
        url::Url::options()
            .base_url(Some(base_url.as_url()))
            .encoding_override(Some(&|input| {
                servo_url::encoding::encode_as_url_query_string(input, encoding)
            }))
            .parse(url)
            .map(ServoUrl::from)
    }

    /// <https://html.spec.whatwg.org/multipage/#allowed-to-use>
    pub(crate) fn allowed_to_use_feature(&self, feature: PermissionName) -> bool {
        // Step 1. If document's browsing context is null, then return false.
        if !self.has_browsing_context {
            return false;
        }

        // Step 2. If document is not fully active, then return false.
        if !self.is_fully_active() {
            return false;
        }

        // Step 3. If the result of running is feature enabled in document for origin on
        // feature, document, and document's origin is "Enabled", then return true.
        // Step 4. Return false.
        // TODO: All other features are currently enabled for `Document`s because we do not
        // implement the whole of the Permissions Policy specification.
        match feature {
            PermissionName::Camera => self.allows(FrameFeature::Camera),
            PermissionName::Microphone => self.allows(FrameFeature::Microphone),
            PermissionName::Geolocation => self.allows(FrameFeature::Geolocation),
            _ => true,
        }
    }

    /// Add an [`IntersectionObserver`] to the [`Document`], to be processed in the [`Document`]'s event loop.
    /// <https://github.com/w3c/IntersectionObserver/issues/525>
    pub(crate) fn add_intersection_observer(&self, intersection_observer: &IntersectionObserver) {
        self.intersection_observers
            .borrow_mut()
            .push(Dom::from_ref(intersection_observer));
    }

    /// Remove an [`IntersectionObserver`] from [`Document`], ommiting it from the event loop.
    /// An observer without any target, ideally should be removed to be conformant with
    /// <https://w3c.github.io/IntersectionObserver/#lifetime>.
    pub(crate) fn remove_intersection_observer(
        &self,
        intersection_observer: &IntersectionObserver,
    ) {
        self.intersection_observers
            .borrow_mut()
            .retain(|observer| *observer != intersection_observer)
    }

    /// <https://html.spec.whatwg.org/multipage/#start-intersection-observing-a-lazy-loading-element>
    pub(crate) fn start_intersection_observing_a_lazy_loading_element(
        &self,
        cx: &mut JSContext,
        element: &Element,
    ) {
        // Step 2: create the observer if it is still null.
        let observer = self
            .lazy_load_intersection_observer
            .or_init(|| IntersectionObserver::new_lazy_load(cx, &self.window));
        observer.Observe(cx.no_gc(), element);
    }

    /// <https://html.spec.whatwg.org/multipage/#stop-intersection-observing-a-lazy-loading-element>
    pub(crate) fn stop_intersection_observing_a_lazy_loading_element(
        &self,
        no_gc: &NoGC,
        element: &Element,
    ) {
        // The spec asserts the observer is not null. We skip quietly instead,
        // because navigation code may call this for iframes that were
        // never observed (for example ones with a `src` attribute).
        if let Some(observer) = self.lazy_load_intersection_observer.get() {
            observer.Unobserve(no_gc, element);
        }
    }

    /// Added for Sanderling: the video hears when it comes near the visible part of the page
    /// and when it leaves it.
    pub(crate) fn watch_video(&self, cx: &mut JSContext, video: &Element) {
        let observer = self
            .video_intersection_observer
            .or_init(|| IntersectionObserver::new_for_videos(cx, &self.window));
        observer.Observe(cx.no_gc(), video);
    }

    /// Added for Sanderling: the end of [`Self::watch_video`].
    pub(crate) fn stop_watching_video(&self, no_gc: &NoGC, video: &Element) {
        if let Some(observer) = self.video_intersection_observer.get() {
            observer.Unobserve(no_gc, video);
        }
    }

    /// <https://w3c.github.io/IntersectionObserver/#update-intersection-observations-algo>
    pub(crate) fn update_intersection_observer_steps(
        &self,
        cx: &mut JSContext,
        time: CrossProcessInstant,
    ) {
        if self.intersection_observers.borrow().is_empty() {
            return;
        }
        // Ensure that any layout changes are flushed for subsequent queries.
        self.window()
            .reflow_for_non_flushing_update_the_rendering_queries(cx);

        // Step 1-2
        for intersection_observer in &*self.intersection_observers.borrow() {
            self.update_single_intersection_observer_steps(cx, intersection_observer, time);
        }
    }

    /// Step 2.1-2.2 of <https://w3c.github.io/IntersectionObserver/#update-intersection-observations-algo>
    fn update_single_intersection_observer_steps(
        &self,
        cx: &mut JSContext,
        intersection_observer: &IntersectionObserver,
        time: CrossProcessInstant,
    ) {
        // Step 1
        // > Let rootBounds be observer’s root intersection rectangle.
        let root_bounds = intersection_observer.root_intersection_rectangle();

        // Step 2
        // > For each target in observer’s internal [[ObservationTargets]] slot,
        // > processed in the same order that observe() was called on each target:
        intersection_observer.update_intersection_observations_steps(cx, self, time, root_bounds);
    }

    /// <https://w3c.github.io/IntersectionObserver/#notify-intersection-observers-algo>
    pub(crate) fn notify_intersection_observers(&self, cx: &mut JSContext) {
        // Step 1
        // > Set document’s IntersectionObserverTaskQueued flag to false.
        self.intersection_observer_task_queued.set(false);

        // Step 2
        // > Let notify list be a list of all IntersectionObservers whose root is in the DOM tree of document.
        // We will copy the observers because callback could modify the current list.
        // It will rooted to prevent GC in the iteration.
        rooted_vec!(let notify_list <- self.intersection_observers.clone().take().into_iter());

        // Step 3
        // > For each IntersectionObserver object observer in notify list, run these steps:
        for intersection_observer in notify_list.iter() {
            // Step 3.1-3.5
            intersection_observer.invoke_callback_if_necessary(cx);
        }
    }

    /// Added for Sanderling: loads the lazy images that have come near the visible part of the page.
    /// The task for that would wait behind all the scripts of a page that loads, and the first
    /// picture of the page with it. Scripts cannot tell the difference. Call this after the page was
    /// drawn, also in the middle of parsing.
    pub(crate) fn load_lazy_images_in_view(&self, cx: &mut JSContext) {
        let Some(observer) = self.lazy_load_intersection_observer.get() else {
            return;
        };
        self.update_single_intersection_observer_steps(cx, &observer, CrossProcessInstant::now());
        observer.load_images_in_view(cx);
    }

    /// <https://w3c.github.io/IntersectionObserver/#queue-intersection-observer-task>
    pub(crate) fn queue_an_intersection_observer_task(&self) {
        // Step 1
        // > If document’s IntersectionObserverTaskQueued flag is set to true, return.
        if self.intersection_observer_task_queued.get() {
            return;
        }

        // Step 2
        // > Set document’s IntersectionObserverTaskQueued flag to true.
        self.intersection_observer_task_queued.set(true);

        // Step 3
        // > Queue a task on the IntersectionObserver task source associated with
        // > the document's event loop to notify intersection observers.
        let document = Trusted::new(self);
        self.owner_global()
            .task_manager()
            .intersection_observer_task_source()
            .queue(task!(notify_intersection_observers: move |cx| {
                document.root().notify_intersection_observers(cx);
            }));
    }

    pub(crate) fn store_lcp_candidate(&self, candidate: LCPCandidate, element: Option<&Element>) {
        self.lcp_candidates.borrow_mut().insert(
            candidate.id,
            LCPCandidateAndElement {
                element: element.map(Dom::from_ref),
                candidate,
            },
        );
    }

    pub(crate) fn store_container_timing_record(
        &self,
        record: ContainerTimingRecord,
        identifier: String,
        root_element: &Element,
        last_painted_element: Option<&Element>,
    ) {
        self.container_timing_records.borrow_mut().insert(
            record.id,
            ContainerTimingRecordAndElements {
                identifier: RefCell::new(identifier),
                root_element: Dom::from_ref(root_element),
                last_painted_element: last_painted_element.map(Dom::from_ref),
                record,
            },
        );
    }

    /// Build the `PerformanceContainerTiming` entries for the Container Timing updates
    /// that were presented in the frame composited at `paint_time`.
    fn container_timing_entries(
        &self,
        cx: &mut JSContext,
        paint_time: CrossProcessInstant,
        ids: Vec<ContainerTimingID>,
    ) -> Vec<DomRoot<PerformanceEntry>> {
        ids.into_iter()
            .filter_map(|id| {
                rooted!(&in(cx) let stored = self
                    .container_timing_records
                    .safe_borrow_mut(cx)
                    .remove(&id));
                let Some(stored) = &*stored else {
                    return None;
                };
                // The first frame that painted anything for this container fixes its
                // `firstRenderTime`; every later update to the same container carries
                // that same value forward.
                let first_render_time = *self
                    .container_first_render_times
                    .safe_borrow_mut(cx)
                    .entry(stored.record.root_element)
                    .or_insert(paint_time);
                let identifier = mem::take(&mut *stored.identifier.borrow_mut());
                Some(DomRoot::upcast::<PerformanceEntry>(
                    PerformanceContainerTiming::new(
                        cx,
                        self.window.as_global_scope(),
                        identifier.into(),
                        stored.record.intersection_rect,
                        stored.record.size,
                        first_render_time,
                        paint_time,
                        stored.last_painted_element.as_deref(),
                        Some(&stored.root_element),
                    ),
                ))
            })
            .collect()
    }

    pub(crate) fn handle_paint_metric(&self, cx: &mut JSContext, event: PaintMetricEvent) {
        if matches!(event, PaintMetricEvent::OldTransitionPictures) {
            if let Some(transition) = self.active_view_transition() {
                transition.old_pictures_are_painted();
            }
            return;
        }
        let metrics = self.interactive_time.borrow();
        let entry = match event {
            PaintMetricEvent::OldTransitionPictures => return,
            PaintMetricEvent::FirstPaint(paint_timing_info, first_reflow) => {
                let time = paint_timing_info.default_paint_timestamp();
                recording::between(Kind::Moment, || "first paint".into(), time, time);
                metrics.set_first_paint(time, first_reflow);
                DomRoot::upcast::<PerformanceEntry>(PerformancePaintTiming::new(
                    cx,
                    self.window.as_global_scope(),
                    ProgressiveWebMetricType::FirstPaint,
                    paint_timing_info,
                ))
            },
            PaintMetricEvent::FirstContentfulPaint(paint_timing_info, first_reflow) => {
                let time = paint_timing_info.default_paint_timestamp();
                recording::between(Kind::Moment, || "first contentful paint".into(), time, time);
                metrics.set_first_contentful_paint(
                    paint_timing_info.default_paint_timestamp(),
                    first_reflow,
                );
                DomRoot::upcast::<PerformanceEntry>(PerformancePaintTiming::new(
                    cx,
                    self.window.as_global_scope(),
                    ProgressiveWebMetricType::FirstContentfulPaint,
                    paint_timing_info,
                ))
            },
            PaintMetricEvent::LargestContentfulPaint(paint_timing_info, id) => {
                rooted!(&in(cx) let stored_candidate = self.lcp_candidates.borrow_mut().remove(&id));
                let Some(stored_candidate) = &*stored_candidate else {
                    warn!("Received LCP paint metric for unknown candidate: {id:?}");
                    return;
                };
                metrics
                    .set_largest_contentful_paint(id, paint_timing_info.default_paint_timestamp());
                DomRoot::upcast::<PerformanceEntry>(LargestContentfulPaint::new(
                    cx,
                    self.window.as_global_scope(),
                    &stored_candidate.candidate,
                    stored_candidate.element.as_deref(),
                    stored_candidate.candidate.load_time,
                    paint_timing_info,
                ))
            },
            // Unlike the other paint metrics, a single composited frame can present
            // several Container Timing updates at once, so this queues its own entries
            // rather than producing one.
            PaintMetricEvent::ContainerTiming(paint_time, ids) => {
                drop(metrics);
                for entry in self.container_timing_entries(cx, paint_time, ids) {
                    self.window.Performance(cx).queue_entry(&entry);
                }
                return;
            },
        };
        self.window.Performance(cx).queue_entry(&entry);
    }

    /// <https://html.spec.whatwg.org/multipage/#document-write-steps>
    fn write(
        &self,
        cx: &mut JSContext,
        text: Vec<TrustedHTMLOrString>,
        line_feed: bool,
        containing_class: &str,
        field: &str,
    ) -> ErrorResult {
        // Step 1: Let string be the empty string.
        let mut strings: Vec<String> = Vec::with_capacity(text.len());
        // Step 2: Let isTrusted be false if text contains a string; otherwise true.
        let mut is_trusted = true;
        // Step 3: For each value of text:
        for value in text {
            match value {
                // Step 3.1: If value is a TrustedHTML object, then append value's associated data to string.
                TrustedHTMLOrString::TrustedHTML(trusted_html) => {
                    strings.push(trusted_html.to_string());
                },
                TrustedHTMLOrString::String(str_) => {
                    // Step 2: Let isTrusted be false if text contains a string; otherwise true.
                    is_trusted = false;
                    // Step 3.2: Otherwise, append value to string.
                    strings.push(str_.into());
                },
            };
        }
        let mut string = itertools::join(strings, "");
        // Step 4: If isTrusted is false, set string to the result of invoking the
        // Get Trusted Type compliant string algorithm with TrustedHTML,
        // this's relevant global object, string, sink, and "script".
        if !is_trusted {
            string = TrustedHTML::get_trusted_type_compliant_string(
                cx,
                &self.global(),
                TrustedHTMLOrString::String(string.into()),
                &format!("{} {}", containing_class, field),
            )?
            .str()
            .to_owned();
        }
        // Step 5: If lineFeed is true, append U+000A LINE FEED to string.
        if line_feed {
            string.push('\n');
        }
        // Step 6: If document is an XML document, then throw an "InvalidStateError" DOMException.
        if !self.is_html_document() {
            return Err(Error::InvalidState(Some(
                "Document must be a HTML document".into(),
            )));
        }

        // Step 7: If document's throw-on-dynamic-markup-insertion counter is greater than 0,
        // then throw an "InvalidStateError" DOMException.
        if self.throw_on_dynamic_markup_insertion_counter.get() > 0 {
            return Err(Error::InvalidState(Some(
                "A custom element constructor attempted to open, close or write to this document"
                    .into(),
            )));
        }

        // Step 8: If document's active parser was aborted is true, then return.
        if self.active_parser_was_aborted.get() {
            return Ok(());
        }

        let parser = match self.get_current_parser() {
            Some(ref parser) if parser.can_write() => DomRoot::from_ref(&**parser),
            // Step 9: If the insertion point is undefined, then:
            _ => {
                // Step 9.1: If document's unload counter is greater than 0 or
                // document's ignore-destructive-writes counter is greater than 0, then return.
                if self.is_prompting_or_unloading() ||
                    self.ignore_destructive_writes_counter.get() > 0
                {
                    return Ok(());
                }
                // Step 9.2: Run the document open steps with document.
                self.Open(cx, None, None)?;
                self.get_current_parser().unwrap()
            },
        };

        // Steps 10-11.
        parser.write(cx, string.into());

        Ok(())
    }

    pub(crate) fn details_name_groups<'a: 'b, 'b>(
        &'a self,
        no_gc: &'b NoGC,
    ) -> RefMut<'b, DetailsNameGroups> {
        RefMut::map(
            self.details_name_groups.safe_borrow_mut(no_gc),
            |details_name_groups| details_name_groups.get_or_insert_default(),
        )
    }

    pub(crate) fn accessibility_data_mut(&self) -> RefMut<'_, AccessibilityData> {
        self.accessibility_data.borrow_mut()
    }

    pub(crate) fn accessibility_active(&self) -> bool {
        self.window().layout().accessibility_active()
    }

    pub(crate) fn rooted_nodes_for_accessibility_integrity_check(
        &self,
    ) -> Option<FxHashSet<OpaqueNode>> {
        if !self.accessibility_active() {
            return None;
        }

        let mut accessibility_data = self.accessibility_data_mut();

        if pref!(expensive_accessibility_test_assertions_enabled) {
            return Some(accessibility_data.unroot_and_drain_all_removed_nodes());
        }

        accessibility_data.unroot_all_removed_nodes();
        None
    }

    pub(crate) fn get_document_element_unrooted<'a>(
        &self,
        no_gc: &'a NoGC,
    ) -> Option<UnrootedDom<'a, Element>> {
        self.upcast::<Node>().child_elements_unrooted(no_gc).next()
    }

    pub(crate) fn collect_reports(
        &self,
        reports: &mut Vec<Report>,
        ops: &mut MallocSizeOfOps,
    ) -> HashSet<*const JSObject> {
        let mut computed_objects = HashSet::new();
        let mut sizes = DocumentSizes::default();

        for node in self
            .upcast::<Node>()
            .traverse_preorder(ShadowIncluding::Yes)
        {
            let size = compute_size(node.jsobject(), ops, &computed_objects, None);

            match node.type_id() {
                NodeTypeId::Element(_) => {
                    sizes.element_nodes_size += size;

                    let element = node.downcast::<Element>().expect("node must be Element");
                    for attr in element.attrs().borrow().iter() {
                        if let Some(attr) = attr.as_attr() {
                            let size = compute_size(
                                attr.upcast::<Node>().jsobject(),
                                ops,
                                &computed_objects,
                                None,
                            );
                            sizes.attribute_nodes_size += size;
                            computed_objects.insert(attr.upcast::<Node>().jsobject());
                        }
                    }
                },
                NodeTypeId::CharacterData(_) => sizes.text_nodes_size += size,
                _ => sizes.other_nodes_size += size,
            };

            computed_objects.insert(node.jsobject());
        }

        let prefix = format!("url({})", self.url());
        reports.push(Report {
            path: path![prefix, "js", "dom", "element-nodes"],
            kind: ReportKind::ExplicitJemallocHeapSize,
            size: sizes.element_nodes_size,
        });
        reports.push(Report {
            path: path![prefix, "js", "dom", "text-nodes"],
            kind: ReportKind::ExplicitJemallocHeapSize,
            size: sizes.text_nodes_size,
        });
        reports.push(Report {
            path: path![prefix, "js", "dom", "attribute-nodes"],
            kind: ReportKind::ExplicitJemallocHeapSize,
            size: sizes.attribute_nodes_size,
        });
        reports.push(Report {
            path: path![prefix, "js", "dom", "other-nodes"],
            kind: ReportKind::ExplicitJemallocHeapSize,
            size: sizes.other_nodes_size,
        });

        computed_objects
    }

    pub(crate) fn node_iterators(&self) -> &DOMTracker<NodeIterator> {
        &self.node_iterators
    }

    /// Get a reference to this [`Document`]'s vector of weak live ranges.
    pub(crate) fn live_ranges(&self) -> &WeakRangeVec {
        &self.live_ranges
    }

    pub(crate) fn gained_or_lost_system_focus(&self, cx: &mut JSContext, gained_focus: bool) {
        let focus_handler = self.focus_handler();
        if !self.is_fully_active() || !focus_handler.has_focus() {
            return;
        }
        focus_handler.gained_or_lost_system_focus(cx, gained_focus);
        self.refresh_focus_rendering();
    }

    pub(crate) fn refresh_focus_rendering(&self) {
        self.window().layout().set_needs_new_display_list();
    }
}

/// Holds DOM object memory sizes for fine-grained memory reports.
#[derive(Default)]
struct DocumentSizes {
    element_nodes_size: usize,
    text_nodes_size: usize,
    attribute_nodes_size: usize,
    other_nodes_size: usize,
}

impl<'dom> LayoutDom<'dom, Document> {
    #[inline]
    pub(crate) fn is_html_document_for_layout(&self) -> bool {
        self.unsafe_get().is_html_document
    }

    #[inline]
    pub(crate) fn encoding_for_layout(&self) -> &'static Encoding {
        self.unsafe_get().encoding.get()
    }

    #[inline]
    pub(crate) fn quirks_mode(self) -> QuirksMode {
        self.unsafe_get().quirks_mode.get()
    }

    #[inline]
    pub(crate) fn shared_style_locks(self) -> &'dom SharedRwLocks {
        self.unsafe_get().shared_style_locks()
    }

    #[inline]
    pub(crate) fn flush_shadow_root_stylesheets_if_necessary(
        self,
        stylist: &mut Stylist,
        guard: &SharedRwLockReadGuard,
    ) -> bool {
        (*self.unsafe_get()).flush_shadow_root_stylesheets_if_necessary_for_layout(stylist, guard)
    }

    #[expect(unsafe_code)]
    pub(crate) fn shadow_roots_for_layout(
        self,
    ) -> impl Iterator<Item = LayoutDom<'dom, ShadowRoot>> {
        let shadow_roots = unsafe { self.unsafe_get().shadow_roots.borrow_for_layout() };
        shadow_roots
            .iter()
            .map(|shadow_root| unsafe { shadow_root.to_layout() })
    }

    pub(crate) fn elements_with_id(self, id: &Atom) -> &[LayoutDom<'dom, Element>] {
        self.unsafe_get().id_map.get_all_for_layout(id)
    }

    pub(crate) fn url_for_layout(self) -> ServoUrl {
        self.unsafe_get().url.borrow().clone()
    }

    #[expect(unsafe_code)]
    pub(crate) fn visible_selection_for_layout(&self) -> Option<LayoutDom<'dom, Selection>> {
        unsafe { self.unsafe_get().selection.to_layout() }
    }

    pub(crate) fn default_language_for_layout(&self) -> AtomicRef<'dom, Option<String>> {
        self.unsafe_get().default_language.borrow()
    }
}

// https://html.spec.whatwg.org/multipage/#is-a-registrable-domain-suffix-of-or-is-equal-to
// The spec says to return a bool, we actually return an Option<Host> containing
// the parsed host in the successful case, to avoid having to re-parse the host.
pub(crate) fn get_registrable_domain_suffix_of_or_is_equal_to(
    host_suffix_string: &str,
    original_host: Host,
) -> Option<Host> {
    // Step 1
    if host_suffix_string.is_empty() {
        return None;
    }

    // Step 2-3.
    let host = match Host::parse(host_suffix_string) {
        Ok(host) => host,
        Err(_) => return None,
    };

    // Step 4.
    if host != original_host {
        // Step 4.1
        let host = match host {
            Host::Domain(ref host) => host,
            _ => return None,
        };
        let original_host = match original_host {
            Host::Domain(ref original_host) => original_host,
            _ => return None,
        };

        // Step 4.2
        let index = original_host.len().checked_sub(host.len())?;
        let (prefix, suffix) = original_host.split_at(index);

        if !prefix.ends_with('.') {
            return None;
        }
        if suffix != host {
            return None;
        }

        // Step 4.3
        if is_pub_domain(host) {
            return None;
        }
    }

    // Step 5
    Some(host)
}

/// <https://url.spec.whatwg.org/#network-scheme>
fn url_has_network_scheme(url: &ServoUrl) -> bool {
    matches!(url.scheme(), "ftp" | "http" | "https")
}

#[derive(Clone, Copy, Eq, JSTraceable, MallocSizeOf, PartialEq)]
pub(crate) enum HasBrowsingContext {
    No,
    Yes,
}

impl Document {
    #[expect(clippy::too_many_arguments)]
    pub(crate) fn new_inherited(
        window: &Window,
        has_browsing_context: HasBrowsingContext,
        url: Option<ServoUrl>,
        about_base_url: Option<ServoUrl>,
        origin: MutableOrigin,
        is_html_document: IsHTMLDocument,
        content_type: Option<Mime>,
        last_modified: Option<String>,
        activity: DocumentActivity,
        doc_loader: DocumentLoader,
        referrer: Option<String>,
        status_code: Option<u16>,
        is_initial_about_blank: bool,
        allow_declarative_shadow_roots: bool,
        inherited_insecure_requests_policy: Option<InsecureRequestsPolicy>,
        has_trustworthy_ancestor_origin: bool,
        custom_element_reaction_stack: Rc<CustomElementReactionStack>,
        creation_sandboxing_flag_set: SandboxingFlagSet,
        timeline: &DocumentTimeline,
        pipeline_id: PipelineId,
        image_cache: StdArc<dyn ImageCache>,
    ) -> Document {
        let url = url.unwrap_or_else(|| ServoUrl::parse("about:blank").unwrap());

        let frame_type = match window.is_top_level() {
            true => TimerMetadataFrameType::RootWindow,
            false => TimerMetadataFrameType::IFrame,
        };
        let interactive_time = ProgressiveWebMetrics::new(
            window.time_profiler_chan().clone(),
            url.clone(),
            frame_type,
        );

        let content_type = content_type.unwrap_or_else(|| {
            match is_html_document {
                // https://dom.spec.whatwg.org/#dom-domimplementation-createhtmldocument
                IsHTMLDocument::HTMLDocument => "text/html",
                // https://dom.spec.whatwg.org/#concept-document-content-type
                IsHTMLDocument::NonHTMLDocument => "application/xml",
            }
            .parse()
            .unwrap()
        });

        let encoding = content_type
            .get_parameter(CHARSET)
            .and_then(|charset| Encoding::for_label(charset.as_bytes()))
            .unwrap_or(UTF_8);

        let has_focus = window.parent_info().is_none();
        let has_browsing_context = has_browsing_context == HasBrowsingContext::Yes;
        let shared_style_locks = window.script_thread().shared_style_locks().clone();
        // <https://html.spec.whatwg.org/multipage/#creating-a-new-browsing-context>
        // Step 15. Let document be a new Document, with:
        // - mode: "quirks"
        let quirks_mode = if is_initial_about_blank {
            QuirksMode::Quirks
        } else {
            // <https://dom.spec.whatwg.org/#concept-document-quirks>
            QuirksMode::NoQuirks
        };

        Document {
            node: Node::new_document_node(),
            document_or_shadow_root: DocumentOrShadowRoot::new(window),
            window: Dom::from_ref(window),
            has_browsing_context,
            implementation: Default::default(),
            content_type,
            last_modified,
            url: AtomicRefCell::new(url),
            about_base_url: DomRefCell::new(about_base_url),
            quirks_mode: Cell::new(quirks_mode),
            event_handler: DocumentEventHandler::new(window),
            focus_handler: DocumentFocusHandler::new(window, has_focus),
            overlay_handler: Default::default(),
            small_window_video: Default::default(),
            embedder_controls: DocumentEmbedderControls::new(window),
            id_map: TreeOrderedIndexMap::id(),
            name_map: TreeOrderedIndexMap::name(),
            // https://dom.spec.whatwg.org/#concept-document-encoding
            encoding: Cell::new(encoding),
            is_html_document: is_html_document == IsHTMLDocument::HTMLDocument,
            activity: Cell::new(activity),
            tag_map: DomRefCell::new(HashMapTracedValues::new_fx()),
            tagns_map: DomRefCell::new(HashMapTracedValues::new_fx()),
            classes_map: DomRefCell::new(HashMapTracedValues::new()),
            all: Default::default(),
            images: Default::default(),
            embeds: Default::default(),
            links: Default::default(),
            forms: Default::default(),
            scripts: Default::default(),
            anchors: Default::default(),
            applets: Default::default(),
            iframes: IFrameCollection::new(),
            shared_style_locks,
            stylesheets: DomRefCell::new(DocumentStylesheetSet::new()),
            has_unknown_stylesheet_changes: Cell::new(false),
            stylesheet_list: MutNullableDom::new(None),
            // https://html.spec.whatwg.org/multipage/#current-document-readiness
            // > Each Document has a current document readiness, a string, initially "complete".
            ready_state: Cell::new(DocumentReadyState::Complete),
            current_script: Default::default(),
            current_the_end_loading_phase: Default::default(),
            pending_parsing_blocking_script: Default::default(),
            script_blocking_stylesheet_set: Default::default(),
            render_blocking_element_count: Default::default(),
            deferred_scripts: Default::default(),
            asap_in_order_scripts_list: Default::default(),
            asap_scripts_set: Default::default(),
            animation_frame_ident: Cell::new(0),
            animation_frame_list: DomRefCell::new(VecDeque::new()),
            running_animation_callbacks: Cell::new(false),
            loader: DomRefCell::new(doc_loader),
            current_parser: Default::default(),
            base_element: Default::default(),
            target_base_element: Default::default(),
            ancestor_origins_list: Default::default(),
            internal_ancestor_origin_objects_list: Default::default(),
            parent_place: Default::default(),
            privacy_control: Default::default(),
            frame_features: Default::default(),
            declared_features: Default::default(),
            reserved_deferred_fetch: Default::default(),
            has_asked_for_keys: Default::default(),
            has_protected_film: Default::default(),
            is_edited: Cell::default(),
            scroll_to: Cell::default(),
            fragment_scroll: Cell::default(),
            appropriate_template_contents_owner_document: Default::default(),
            pending_restyles: DomRefCell::new(FxHashMap::default()),
            late_shadow_trees: Default::default(),
            directions: Default::default(),
            parents_changed_for_has_selectors: Default::default(),
            nodes_moved_for_has_selectors: Default::default(),
            needs_restyle: Cell::new(RestyleReason::DOMChanged),
            fonts_changed: Default::default(),
            origin: DomRefCell::new(origin),
            referrer,
            target_element: MutNullableDom::new(None),
            policy_container: DomRefCell::new(StdArc::new(PolicyContainer::default())),
            origin_keyed: Cell::new(false),
            preloaded_resources: Default::default(),
            ignore_destructive_writes_counter: Default::default(),
            ignore_opens_during_unload_counter: Default::default(),
            spurious_animation_frames: Cell::new(0),
            form_id_listener_map: Default::default(),
            interactive_time: DomRefCell::new(interactive_time),
            tti_window: DomRefCell::new(InteractiveWindow::default()),
            throw_on_dynamic_markup_insertion_counter: Cell::new(0),
            page_showing: Cell::new(false),
            salvageable: Cell::new(true),
            active_parser_was_aborted: Cell::new(false),
            fired_unload: Cell::new(false),
            responsive_images: Default::default(),
            navigation_timing: Default::default(),
            resource_fetch_timing: RefCell::new(None),
            completely_loaded: Cell::new(false),
            script_and_layout_blockers: Cell::new(0),
            delayed_tasks: Default::default(),
            shadow_roots: Default::default(),
            shadow_roots_styles_changed: Cell::new(false),
            media_controls: DomRefCell::new(HashMap::new()),
            dirty_canvases: DomRefCell::new(Default::default()),
            has_redrawn_inline_svg: Cell::new(false),
            inline_svgs_being_drawn: Default::default(),
            undrawn_inline_svgs: Default::default(),
            sized_inline_svgs: Default::default(),
            finished_svg_scripts: Default::default(),
            html_streams: DomRefCell::new(WeakRefVec::new()),
            is_destroyed: Cell::new(false),
            has_pending_animated_image_update: Cell::new(false),
            selection: MutNullableDom::new(None),
            timeline: Dom::from_ref(timeline),
            animation_manager: AnimationManager::new(),
            active_view_transition: Default::default(),
            has_been_revealed: Default::default(),
            has_told_of_next_page: Default::default(),
            transition_callbacks: Default::default(),
            old_transition_pictures: Default::default(),
            dirty_root: Default::default(),
            declarative_refresh: Default::default(),
            resize_observers: Default::default(),
            fonts: Default::default(),
            // Changed for Sanderling: see `start_in_hidden_tab` and `set_tab_hidden`.
            visibility_state: Cell::new(DocumentVisibilityState::Visible),
            is_tab_hidden: Cell::new(false),
            status_code,
            is_initial_about_blank: Cell::new(is_initial_about_blank),
            allow_declarative_shadow_roots: Cell::new(allow_declarative_shadow_roots),
            is_for_parsed_fragment: Cell::new(false),
            inherited_insecure_requests_policy: Cell::new(inherited_insecure_requests_policy),
            has_trustworthy_ancestor_origin: Cell::new(has_trustworthy_ancestor_origin),
            intersection_observer_task_queued: Cell::new(false),
            intersection_observers: Default::default(),
            lazy_load_intersection_observer: Default::default(),
            video_intersection_observer: Default::default(),
            highlighted_dom_node: Default::default(),
            lcp_candidates: DomRefCell::new(Default::default()),
            paint_timing_info: Cell::new(PaintTimingInfo::now()),
            container_timing_records: DomRefCell::new(Default::default()),
            container_first_render_times: DomRefCell::new(Default::default()),
            adopted_stylesheets: Default::default(),
            stylesheet_adopters: Default::default(),
            pending_scroll_events: Default::default(),
            ongoing_scrolls: Default::default(),
            snapped_boxes: Default::default(),
            new_snap_containers: Default::default(),
            layout_moved_snapped_boxes: Default::default(),
            awaited_scrolls: Default::default(),
            started_scrolls: Default::default(),
            rendering_update_reasons: Default::default(),
            waiting_on_canvas_image_updates: Cell::new(false),
            root_removal_noted: Cell::new(true),
            current_rendering_epoch: Default::default(),
            custom_element_reaction_stack,
            active_sandboxing_flag_set: Cell::new(creation_sandboxing_flag_set),
            creation_sandboxing_flag_set: Cell::new(creation_sandboxing_flag_set),
            sprite_files: Default::default(),
            favicon: RefCell::new(None),
            ever_had_favicon_link: Cell::new(false),
            websockets: DOMTracker::new(),
            audio_contexts: DOMTracker::new(),
            active_media_elements: Default::default(),
            wake_locks: Default::default(),
            keeps_screen_on: Default::default(),
            waiting_media_elements: Default::default(),
            details_name_groups: Default::default(),
            protocol_handler_automation_mode: Default::default(),
            layout_animations_test_enabled: pref!(layout_animations_test_enabled),
            state_override: Default::default(),
            value_override: Default::default(),
            typing_in_link: Default::default(),
            design_mode_enabled: Default::default(),
            is_person_typing: Default::default(),
            default_single_line_container_name: Default::default(),
            css_styling_flag: Default::default(),
            edit_history: Default::default(),
            spelling: Default::default(),
            composition: Default::default(),
            caret_column: Default::default(),
            accessibility_data: Default::default(),
            iframe_load_in_progress: Default::default(),
            mute_iframe_load: Default::default(),
            timers: OneshotTimers::new(window.upcast()),
            pipeline_id,
            task_manager: Rc::new(TaskManager::new(
                Some(window.event_loop_sender()),
                pipeline_id,
                None,
            )),
            image_cache,
            history: Default::default(),
            theme_override: Default::default(),
            default_language: Default::default(),
            window_detached: Default::default(),
            live_ranges: Default::default(),
            node_iterators: DOMTracker::new(),
            module_map: Default::default(),
        }
    }

    pub(crate) fn detach_window(&self) {
        self.window_detached.set(true);

        // Note: This is step 7 of "destroy a document"
        // <https://html.spec.whatwg.org/multipage/#destroy-a-document>. Eventually
        // document replacement should call `Document::destroy` via step 20 in
        // "unload" <https://html.spec.whatwg.org/multipage/#unload-a-document>.
        self.task_manager()
            .cancel_all_tasks_and_ignore_future_tasks();
    }

    pub(crate) fn window_detached(&self) -> bool {
        self.window_detached.get()
    }

    /// Returns a policy value that should be used for fetches initiated by this document.
    pub(crate) fn insecure_requests_policy(&self) -> InsecureRequestsPolicy {
        if let Some(csp_list) = self.get_csp_list().as_ref() {
            for policy in &csp_list.0 {
                if policy.contains_a_directive_whose_name_is("upgrade-insecure-requests") &&
                    policy.disposition == PolicyDisposition::Enforce
                {
                    return InsecureRequestsPolicy::Upgrade;
                }
            }
        }

        self.inherited_insecure_requests_policy
            .get()
            .unwrap_or(InsecureRequestsPolicy::DoNotUpgrade)
    }

    /// Get the [`Document`]'s [`DocumentEventHandler`].
    pub(crate) fn event_handler(&self) -> &DocumentEventHandler {
        &self.event_handler
    }

    /// Get the [`Document`]'s [`DocumentFocusHandler`].
    pub(crate) fn focus_handler(&self) -> &DocumentFocusHandler {
        &self.focus_handler
    }

    /// Get the [`Document`]'s [`DocumentOverlayHandler`].
    pub(crate) fn overlay_handler(&self) -> &DocumentOverlayHandler {
        self.overlay_handler
            .get_or_init(|| DocumentOverlayHandler::new(self))
    }

    /// Get the [`Document`]'s [`DocumentEmbedderControls`].
    pub(crate) fn embedder_controls(&self) -> &DocumentEmbedderControls {
        &self.embedder_controls
    }

    /// Whether or not this [`Document`] has any pending scroll events to be processed during
    /// "update the rendering."
    fn has_pending_scroll_events(&self) -> bool {
        !self.pending_scroll_events.borrow().is_empty()
    }

    /// Add a [`RenderingUpdateReason`] to this [`Document`] which will trigger a
    /// rendering update at a later time.
    pub(crate) fn add_rendering_update_reason(&self, reason: RenderingUpdateReason) {
        self.rendering_update_reasons
            .set(self.rendering_update_reasons.get().union(reason));
    }

    /// Clear all [`RenderingUpdateReason`]s from this [`Document`].
    pub(crate) fn clear_rendering_update_reasons(&self) {
        self.rendering_update_reasons
            .set(RenderingUpdateReason::empty())
    }

    /// Prevent any JS or layout from running until the corresponding call to
    /// `remove_script_and_layout_blocker`. Used to isolate periods in which
    /// the DOM is in an unstable state and should not be exposed to arbitrary
    /// web content. Any attempts to invoke content JS or query layout during
    /// that time will trigger a panic. `add_delayed_task` will cause the
    /// provided task to be executed as soon as the last blocker is removed.
    pub(crate) fn add_script_and_layout_blocker(&self) {
        self.script_and_layout_blockers
            .set(self.script_and_layout_blockers.get() + 1);
    }

    /// Terminate the period in which JS or layout is disallowed from running.
    /// If no further blockers remain, any delayed tasks in the queue will
    /// be executed in queue order until the queue is empty.
    pub(crate) fn remove_script_and_layout_blocker(&self, cx: &mut JSContext) {
        assert!(self.script_and_layout_blockers.get() > 0);
        self.script_and_layout_blockers
            .set(self.script_and_layout_blockers.get() - 1);
        while self.script_and_layout_blockers.get() == 0 {
            let Some(task) = self.delayed_tasks.borrow_mut().pop_front() else {
                return;
            };
            task.run_box(cx);
        }
    }

    /// Enqueue a task to run as soon as any JS and layout blockers are removed.
    pub(crate) fn add_delayed_task<T: 'static + NonSendTaskBox>(&self, task: T) {
        self.delayed_tasks.borrow_mut().push_back(Box::new(task));
    }

    /// Returns true if the DOM is in a state that will allow running content JS or
    /// performing a layout operation.
    pub(crate) fn is_safe_to_run_script_or_layout(&self) -> bool {
        self.script_and_layout_blockers.get() == 0
    }

    /// Assert that the DOM is in a state that will allow running content JS or
    /// performing a layout operation.
    pub(crate) fn ensure_safe_to_run_script_or_layout(&self) {
        assert!(
            self.is_safe_to_run_script_or_layout(),
            "Attempt to use script or layout while DOM not in a stable state"
        );
    }

    #[expect(clippy::too_many_arguments)]
    pub(crate) fn new(
        cx: &mut JSContext,
        window: &Window,
        has_browsing_context: HasBrowsingContext,
        url: Option<ServoUrl>,
        about_base_url: Option<ServoUrl>,
        origin: MutableOrigin,
        doctype: IsHTMLDocument,
        content_type: Option<Mime>,
        last_modified: Option<String>,
        activity: DocumentActivity,
        doc_loader: DocumentLoader,
        referrer: Option<String>,
        status_code: Option<u16>,
        is_initial_about_blank: bool,
        allow_declarative_shadow_roots: bool,
        inherited_insecure_requests_policy: Option<InsecureRequestsPolicy>,
        has_trustworthy_ancestor_origin: bool,
        custom_element_reaction_stack: Rc<CustomElementReactionStack>,
        creation_sandboxing_flag_set: SandboxingFlagSet,
        pipeline_id: PipelineId,
        image_cache: StdArc<dyn ImageCache>,
    ) -> DomRoot<Document> {
        Self::new_with_proto(
            cx,
            window,
            None,
            has_browsing_context,
            url,
            about_base_url,
            origin,
            doctype,
            content_type,
            last_modified,
            activity,
            doc_loader,
            referrer,
            status_code,
            is_initial_about_blank,
            allow_declarative_shadow_roots,
            inherited_insecure_requests_policy,
            has_trustworthy_ancestor_origin,
            custom_element_reaction_stack,
            creation_sandboxing_flag_set,
            pipeline_id,
            image_cache,
        )
    }

    #[expect(clippy::too_many_arguments)]
    fn new_with_proto(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
        has_browsing_context: HasBrowsingContext,
        url: Option<ServoUrl>,
        about_base_url: Option<ServoUrl>,
        origin: MutableOrigin,
        doctype: IsHTMLDocument,
        content_type: Option<Mime>,
        last_modified: Option<String>,
        activity: DocumentActivity,
        doc_loader: DocumentLoader,
        referrer: Option<String>,
        status_code: Option<u16>,
        is_initial_about_blank: bool,
        allow_declarative_shadow_roots: bool,
        inherited_insecure_requests_policy: Option<InsecureRequestsPolicy>,
        has_trustworthy_ancestor_origin: bool,
        custom_element_reaction_stack: Rc<CustomElementReactionStack>,
        creation_sandboxing_flag_set: SandboxingFlagSet,
        pipeline_id: PipelineId,
        image_cache: StdArc<dyn ImageCache>,
    ) -> DomRoot<Document> {
        let timeline = DocumentTimeline::new(cx, window);
        // Sanderling: other browsers have an `HTMLDocument` for each HTML page, which scripts of
        // extensions check for. Only its prototype shows.
        rooted!(&in(cx) let mut html_proto = std::ptr::null_mut::<JSObject>());
        if doctype == IsHTMLDocument::HTMLDocument {
            let mut realm = crate::realms::enter_auto_realm(cx, window);
            let cx = &mut realm;
            let global = script_bindings::reflector::DomObject::reflector(window).get_jsobject();
            HTMLDocument_Binding::GetProtoObject::<crate::DomTypeHolder>(
                cx,
                global,
                html_proto.handle_mut(),
            );
        }
        let proto = proto.or((!html_proto.is_null()).then(|| html_proto.handle()));
        let document = reflect_dom_object_with_proto(
            cx,
            Box::new(Document::new_inherited(
                window,
                has_browsing_context,
                url,
                about_base_url,
                origin,
                doctype,
                content_type,
                last_modified,
                activity,
                doc_loader,
                referrer,
                status_code,
                is_initial_about_blank,
                allow_declarative_shadow_roots,
                inherited_insecure_requests_policy,
                has_trustworthy_ancestor_origin,
                custom_element_reaction_stack,
                creation_sandboxing_flag_set,
                &timeline,
                pipeline_id,
                image_cache,
            )),
            window,
            proto,
        );
        {
            let node = document.upcast::<Node>();
            node.set_owner_doc(&document);
        }
        document
    }

    pub(crate) fn get_redirect_count(&self) -> u16 {
        self.resource_fetch_timing()
            .as_ref()
            .map_or(0, |resource_fetch_timing| {
                resource_fetch_timing.redirect_count
            })
    }

    pub(crate) fn set_resource_fetch_timing(&self, timing: ResourceFetchTiming) {
        self.resource_fetch_timing.replace(Some(timing));
    }

    pub(crate) fn resource_fetch_timing(&self) -> Ref<'_, Option<ResourceFetchTiming>> {
        self.resource_fetch_timing.borrow()
    }

    pub(crate) fn navigation_timing(&self) -> Rc<NavigationTiming> {
        self.navigation_timing.clone()
    }

    /// Sanderling: When a step of the request for this page was. The network tells its times only
    /// once all of the page has arrived, and it has none for steps that were left out, such as
    /// connecting on a connection that was open already. As in other browsers, such a step was when
    /// the one before it was, so that `performance.measure()` does not fail.
    pub(crate) fn time_of_request(&self, name: &str) -> Option<CrossProcessInstant> {
        let navigation = self.navigation_timing();
        let timing = self.resource_fetch_timing();
        let timing = timing.as_ref();
        let known = |time: fn(&ResourceFetchTiming) -> Option<CrossProcessInstant>| {
            timing.and_then(time)
        };

        let fetch_start = known(|timing| timing.fetch_start).or(navigation.navigation_start.get());
        let lookup_start = known(|timing| timing.domain_lookup_start).or(fetch_start);
        let connect_start = known(|timing| timing.connect_start).or(lookup_start);
        let connect_end = known(|timing| timing.connect_end).or(connect_start);
        let request_start = known(|timing| timing.request_start).or(connect_end);
        match name {
            "fetchStart" => fetch_start,
            "domainLookupStart" => lookup_start,
            "domainLookupEnd" | "connectStart" => connect_start,
            "connectEnd" => connect_end,
            "requestStart" => request_start,
            // The document is made when the answer begins.
            "responseStart" => known(|timing| timing.response_start)
                .or(navigation.dom_loading.get())
                .or(request_start),
            _ => None,
        }
    }

    pub(crate) fn performance_timing_attribute(
        &self,
        name: &str,
    ) -> Fallible<Option<CrossProcessInstant>> {
        Ok(match name {
            "unloadEventStart" => self.navigation_timing().unload_event_start.get(),
            "unloadEventEnd" => self.navigation_timing().unload_event_end.get(),
            "domInteractive" => self.navigation_timing().dom_interactive.get(),
            "domContentLoadedEventStart" => self
                .navigation_timing()
                .dom_content_loaded_event_start
                .get(),
            "domContentLoadedEventEnd" => {
                self.navigation_timing().dom_content_loaded_event_end.get()
            },
            "domComplete" => self.navigation_timing().dom_complete.get(),
            "loadEventStart" => self.navigation_timing().load_event_start.get(),
            "loadEventEnd" => self.navigation_timing().load_event_end.get(),
            // Added for Sanderling.
            "domLoading" => self.navigation_timing().dom_loading.get(),
            "fetchStart" | "domainLookupStart" | "domainLookupEnd" | "connectStart" |
            "connectEnd" | "requestStart" | "responseStart" => self.time_of_request(name),
            "redirectStart" | "redirectEnd" | "secureConnectionStart" | "responseEnd" => self
                .resource_fetch_timing()
                .as_ref()
                .and_then(|resource_fetch_timing| match name {
                    "redirectStart" => resource_fetch_timing.redirect_start,
                    "redirectEnd" => resource_fetch_timing.redirect_end,
                    "secureConnectionStart" => resource_fetch_timing.secure_connection_start,
                    "responseEnd" => resource_fetch_timing.response_end,
                    _ => None,
                }),
            _ => {
                return Err(Error::Operation(Some(format!(
                    "{name} hasn't been implemented."
                ))));
            },
        })
    }

    pub(crate) fn elements_by_name_count(&self, name: &TracedDOMString) -> u32 {
        if name.is_empty() {
            return 0;
        }
        self.count_node_list(|n| Document::is_element_in_get_by_name(n, name))
    }

    pub(crate) fn elements_by_name_iter<'a>(
        &self,
        no_gc: &'a NoGC,
        name: &'a TracedDOMString,
    ) -> impl Iterator<Item = UnrootedDom<'a, Node>> + 'a {
        self.get_document_element_unrooted(no_gc)
            .into_iter()
            .flat_map(|element| {
                element
                    .upcast::<Node>()
                    .traverse_preorder_unrooted(no_gc, ShadowIncluding::No)
            })
            .filter(move |node| Document::is_element_in_get_by_name(node, name))
    }

    // Note that document.getByName does not match on the same conditions
    // as the document named getter.
    fn is_element_in_get_by_name(node: &Node, name: &TracedDOMString) -> bool {
        let element = match node.downcast::<Element>() {
            Some(element) => element,
            None => return false,
        };
        if element.namespace() != &ns!(html) {
            return false;
        }
        element.get_name().is_some_and(|n| &*n == name)
    }

    fn count_node_list<F: Fn(&Node) -> bool>(&self, callback: F) -> u32 {
        let doc = self.GetDocumentElement();
        let maybe_node = doc.as_deref().map(Castable::upcast::<Node>);
        maybe_node
            .iter()
            .flat_map(|node| node.traverse_preorder(ShadowIncluding::No))
            .filter(|node| callback(node))
            .count() as u32
    }

    fn get_html_element(&self) -> Option<DomRoot<HTMLHtmlElement>> {
        self.GetDocumentElement().and_then(DomRoot::downcast)
    }

    /// Return a reference to the per-ScriptThread shared locks used for stylesheets.
    pub(crate) fn shared_style_locks(&self) -> &SharedRwLocks {
        &self.shared_style_locks
    }

    /// Return a reference to the per-ScriptThread shared lock used for author stylesheets.
    pub(crate) fn style_shared_author_lock(&self) -> &SharedRwLock {
        &self.shared_style_locks.author
    }

    /// Flushes the stylesheet list, and returns whether any stylesheet changed, and whether one
    /// changed in a way that layout does not know.
    pub(crate) fn flush_stylesheets_for_reflow(&self) -> (bool, bool) {
        // NOTE(emilio): The invalidation machinery is used on the replicated
        // list in layout.
        let mut stylesheets = self.stylesheets.borrow_mut();
        let have_changed = stylesheets.has_changed();
        stylesheets.flush_without_invalidation();
        (have_changed, self.has_unknown_stylesheet_changes.take())
    }

    /// Sanderling: a rule at the top level of a stylesheet has come or gone.
    pub(crate) fn note_rule_change(
        &self,
        no_gc: &NoGC,
        stylesheet: Arc<Stylesheet>,
        rule: &CssRule,
        kind: RuleChangeKind,
    ) {
        if self.has_browsing_context() {
            self.window
                .layout_mut()
                .note_rule_change(stylesheet, rule, kind);
        }
        self.note_stylesheet_change(no_gc);
    }

    pub(crate) fn salvageable(&self) -> bool {
        self.salvageable.get()
    }

    /// <https://html.spec.whatwg.org/multipage/#make-document-unsalvageable>
    pub(crate) fn make_document_unsalvageable(&self) {
        // Step 1. Let details be a new not restored reason details whose reason is reason.
        // TODO
        // Step 2. Append details to document's bfcache blocking details.
        // TODO
        // Step 3. Set document's salvageable state to false.
        self.salvageable.set(false);
    }

    /// <https://html.spec.whatwg.org/multipage/#appropriate-template-contents-owner-document>
    pub(crate) fn appropriate_template_contents_owner_document(
        &self,
        cx: &mut JSContext,
    ) -> DomRoot<Document> {
        self.appropriate_template_contents_owner_document
            .or_init(|| {
                let doctype = if self.is_html_document {
                    IsHTMLDocument::HTMLDocument
                } else {
                    IsHTMLDocument::NonHTMLDocument
                };
                let new_doc = Document::new(
                    cx,
                    self.window(),
                    HasBrowsingContext::No,
                    None,
                    None,
                    // https://github.com/whatwg/html/issues/2109
                    MutableOrigin::new(ImmutableOrigin::new_opaque()),
                    doctype,
                    None,
                    None,
                    DocumentActivity::Inactive,
                    DocumentLoader::new(&self.loader()),
                    None,
                    None,
                    false,
                    self.allow_declarative_shadow_roots(),
                    Some(self.insecure_requests_policy()),
                    self.has_trustworthy_ancestor_or_current_origin(),
                    self.custom_element_reaction_stack.clone(),
                    self.creation_sandboxing_flag_set(),
                    self.pipeline_id(),
                    self.image_cache.clone(),
                );
                new_doc
                    .appropriate_template_contents_owner_document
                    .set(Some(&new_doc));
                new_doc
            })
    }

    pub(crate) fn get_element_by_id(&self, no_gc: &NoGC, id: &Atom) -> Option<DomRoot<Element>> {
        self.id_map.get(no_gc, self.upcast(), id)
    }

    pub(crate) fn ensure_pending_restyle(&self, el: &Element) -> RefMut<'_, PendingRestyle> {
        let map = self.pending_restyles.borrow_mut();
        RefMut::map(map, |m| {
            &mut m
                .entry(Dom::from_ref(el))
                .or_insert_with(|| NoTrace(PendingRestyle::default()))
                .0
        })
    }

    /// Sanderling: `input` is shown by nodes of its own, which are made before the next layout.
    pub(crate) fn make_shadow_tree_before_layout(&self, input: &HTMLInputElement) {
        self.late_shadow_trees
            .borrow_mut()
            .insert(Dom::from_ref(input));
    }

    pub(crate) fn directions(&self) -> &Directions {
        &self.directions
    }

    pub(crate) fn forget_late_shadow_tree(&self, input: &HTMLInputElement) {
        let mut late = self.late_shadow_trees.borrow_mut();
        if !late.is_empty() {
            late.remove(&Dom::from_ref(input));
        }
    }

    /// Makes the nodes asked for with [`Self::make_shadow_tree_before_layout`].
    pub(crate) fn make_late_shadow_trees(&self, cx: &mut JSContext) {
        if self.late_shadow_trees.borrow().is_empty() {
            return;
        }
        let inputs: Vec<_> = self
            .late_shadow_trees
            .borrow_mut()
            .drain()
            .map(|input| DomRoot::from_ref(&*input))
            .collect();
        for input in inputs {
            if input.upcast::<Node>().is_connected() {
                input.make_shadow_tree_now(cx);
            }
        }
    }

    /// Sanderling: `element` left the document. Until the next layout it would stay in memory.
    pub(crate) fn forget_pending_restyle(&self, element: &Element) {
        let mut pending = self.pending_restyles.borrow_mut();
        if !pending.is_empty() {
            pending.remove(&Dom::from_ref(element));
        }
    }

    pub(crate) fn element_attr_will_change(&self, el: &Element, attr: AttrRef<'_>) {
        if !el.upcast::<Node>().is_connected() || !self.has_browsing_context {
            // Disconnected elements don’t need styling, and will get a full restyle when/if
            // connected later. For elements created by scripts, it is common to set attributes
            // before inserting them.
            return;
        }

        // FIXME(emilio): Kind of a shame we have to duplicate this.
        //
        // I'm getting rid of the whole hashtable soon anyway, since all it does
        // right now is populate the element restyle data in layout, and we
        // could in theory do it in the DOM I think.
        let mut entry = self.ensure_pending_restyle(el);
        if entry.snapshot.is_none() {
            entry.snapshot = Some(Snapshot::new());
        }
        if attr.local_name() == &local_name!("style") {
            entry.hint.insert(RestyleHint::RESTYLE_STYLE_ATTRIBUTE);
            // Sanderling: keyframes can take values from it.
            self.animation_manager.style_attribute_changes(el.upcast());
        }

        let affects_presentational_hints =
            vtable_for(el.upcast()).attribute_affects_presentational_hints(attr);
        if affects_presentational_hints {
            el.dirty_presentational_hints();
        }
        if affects_presentational_hints ||
            el.check_style_on_self_or_eager_pseudos(|style| {
                if let Some(ref attribute_references) = style.attribute_references {
                    return attribute_references.contains_key(attr.local_name());
                }
                false
            })
        {
            entry.hint.insert(RestyleHint::RESTYLE_SELF);
        }

        let snapshot = entry.snapshot.as_mut().unwrap();
        if attr.local_name() == &local_name!("id") {
            if snapshot.id_changed {
                return;
            }
            snapshot.id_changed = true;
        } else if attr.local_name() == &local_name!("class") {
            if snapshot.class_changed {
                return;
            }
            snapshot.class_changed = true;
        } else {
            snapshot.other_attributes_changed = true;
        }
        let local_name = style::LocalName::cast(attr.local_name());
        if !snapshot.changed_attrs.contains(local_name) {
            snapshot.changed_attrs.push(local_name.clone());
        }
        if snapshot.attrs.is_none() {
            let attrs = el
                .attrs()
                .borrow()
                .iter()
                .map(|attr| (attr.as_identifier(), attr.value().clone()))
                .collect();
            snapshot.attrs = Some(attrs);
        }
    }

    pub(crate) fn set_referrer_policy(&self, policy: ReferrerPolicy) {
        StdArc::make_mut(&mut *self.policy_container.borrow_mut()).set_referrer_policy(policy);
    }

    pub(crate) fn get_referrer_policy(&self) -> ReferrerPolicy {
        self.policy_container.borrow().get_referrer_policy()
    }

    /// Added for Sanderling: whether the address names an element. The target element is only set
    /// once the page has loaded.
    pub(crate) fn has_indicated_element(&self, cx: &mut JSContext) -> bool {
        self.target_element.get().is_some() ||
            self.url().fragment().is_some_and(|fragment| {
                self.select_indicated_part(cx, fragment)
                    .is_some_and(|part| *part != *self.upcast::<Node>())
            })
    }

    /// Added for Sanderling: whether the parser is still at work.
    pub(crate) fn is_loading(&self) -> bool {
        self.ready_state.get() == DocumentReadyState::Loading
    }

    pub(crate) fn set_target_element(&self, no_gc: &NoGC, node: Option<&Element>) {
        if let Some(ref element) = self.target_element.get() {
            element.set_target_state(no_gc, false);
        }

        self.target_element.set(node);

        if let Some(ref element) = self.target_element.get() {
            element.set_target_state(no_gc, true);
        }
    }

    pub(crate) fn incr_ignore_destructive_writes_counter(&self) {
        self.ignore_destructive_writes_counter
            .set(self.ignore_destructive_writes_counter.get() + 1);
    }

    pub(crate) fn decr_ignore_destructive_writes_counter(&self) {
        self.ignore_destructive_writes_counter
            .set(self.ignore_destructive_writes_counter.get() - 1);
    }

    pub(crate) fn is_prompting_or_unloading(&self) -> bool {
        self.ignore_opens_during_unload_counter.get() > 0
    }

    fn incr_ignore_opens_during_unload_counter(&self) {
        self.ignore_opens_during_unload_counter
            .set(self.ignore_opens_during_unload_counter.get() + 1);
    }

    fn decr_ignore_opens_during_unload_counter(&self) {
        self.ignore_opens_during_unload_counter
            .set(self.ignore_opens_during_unload_counter.get() - 1);
    }

    pub(crate) fn reset_form_owner_for_listeners(&self, cx: &mut JSContext, id: &Atom) {
        let map = self.form_id_listener_map.borrow();
        if let Some(listeners) = map.get(id) {
            for listener in listeners {
                listener
                    .as_maybe_form_control()
                    .expect("Element must be a form control")
                    .reset_form_owner(cx);
            }
        }
    }

    pub(crate) fn register_shadow_root(&self, shadow_root: &ShadowRoot) {
        self.shadow_roots
            .borrow_mut()
            .insert(Dom::from_ref(shadow_root));
        self.invalidate_shadow_roots_stylesheets();
    }

    pub(crate) fn unregister_shadow_root(&self, shadow_root: &ShadowRoot) {
        let mut shadow_roots = self.shadow_roots.borrow_mut();
        shadow_roots.remove(&Dom::from_ref(shadow_root));
    }

    /// Whether an element in one of the document's shadow trees may have all the names that `bits`
    /// stand for. See [`Element::subtree_may_have`].
    pub(crate) fn shadow_trees_may_have(&self, no_gc: &NoGC, bits: u64) -> bool {
        self.shadow_roots.borrow().iter().any(|shadow_root| {
            shadow_root
                .upcast::<Node>()
                .children_unrooted(no_gc)
                .filter_map(UnrootedDom::downcast::<Element>)
                .any(|element| element.subtree_may_have(bits))
        })
    }

    pub(crate) fn invalidate_shadow_roots_stylesheets(&self) {
        self.shadow_roots_styles_changed.set(true);
    }

    pub(crate) fn flush_shadow_root_stylesheets_if_necessary_for_layout(
        &self,
        stylist: &mut Stylist,
        guard: &SharedRwLockReadGuard,
    ) -> bool {
        if !self.shadow_roots_styles_changed.get() {
            return false;
        }
        #[expect(unsafe_code)]
        unsafe {
            for shadow_root in self.shadow_roots.borrow_for_layout().iter() {
                let layout: LayoutDom<'_, _> = shadow_root.to_layout();
                layout.flush_stylesheets_for_layout(stylist, guard);
            }
        }
        self.shadow_roots_styles_changed.set(false);
        true
    }

    pub(crate) fn stylesheet_count(&self) -> usize {
        self.stylesheets.borrow().len()
    }

    pub(crate) fn stylesheets_of_elements(&self) -> usize {
        let stylesheets = self.stylesheets.borrow();
        (0..stylesheets.len())
            .filter_map(|index| stylesheets.get(Origin::Author, index))
            .take_while(|sheet| !sheet.owner.is_constructed())
            .count()
    }

    pub(crate) fn stylesheet_at(
        &self,
        cx: &mut JSContext,
        index: usize,
    ) -> Option<DomRoot<CSSStyleSheet>> {
        let stylesheets = self.stylesheets.borrow();

        stylesheets
            .get(Origin::Author, index)
            .and_then(|s| s.owner.get_cssom_object(cx))
    }

    /// Add a stylesheet owned by `owner_node` to the list of document sheets, in the
    /// correct tree position. Additionally, ensure that the owned stylesheet is inserted
    /// before any constructed stylesheet.
    ///
    /// <https://drafts.csswg.org/cssom/#documentorshadowroot-final-css-style-sheets>
    #[cfg_attr(crown, expect(crown::unrooted_must_root))] // Owner needs to be rooted already necessarily.
    pub(crate) fn add_owned_stylesheet(
        &self,
        no_gc: &NoGC,
        owner_node: &Element,
        sheet: Arc<Stylesheet>,
    ) {
        let insertion_point = DocumentOrShadowRoot::stylesheet_after(
            no_gc,
            self.stylesheets.borrow().iter().map(|(sheet, _origin)| sheet),
            owner_node,
        );

        if self.has_browsing_context() {
            // Sanderling: see `implicit_scope_root` of `ServoStylesheetInDocument`, which is only for
            // layout. The parent is never a shadow root here.
            let scope_root = owner_node
                .upcast::<Node>()
                .GetParentElement()
                .map(|parent| {
                    ImplicitScopeRoot::InLightTree(parent.upcast::<Node>().to_opaque_element())
                });
            self.window.layout_mut().add_stylesheet(
                sheet.clone(),
                insertion_point.as_ref().map(|s| s.sheet.clone()),
                scope_root,
            );
        }

        let stylesheets = &mut *self.stylesheets.borrow_mut();
        DocumentOrShadowRoot::add_stylesheet(
            StylesheetSource::Element(Dom::from_ref(owner_node)),
            StylesheetSetRef::Document(stylesheets),
            sheet,
            insertion_point,
            self.style_shared_author_lock(),
        );
    }

    /// Append a constructed stylesheet to the back of document stylesheet set. Because
    /// it would be the last element, we therefore would not mess with the ordering.
    ///
    /// <https://drafts.csswg.org/cssom/#documentorshadowroot-final-css-style-sheets>
    pub(crate) fn append_constructed_stylesheet(&self, cssom_stylesheet: &CSSStyleSheet) {
        debug_assert!(cssom_stylesheet.is_constructed());

        let sheet = cssom_stylesheet.style_stylesheet().clone();

        if self.has_browsing_context() {
            self.add_stylesheet_to_stylist(sheet.clone(), None);
        }

        let stylesheets = &mut *self.stylesheets.borrow_mut();
        DocumentOrShadowRoot::add_stylesheet(
            StylesheetSource::Constructed(Dom::from_ref(cssom_stylesheet)),
            StylesheetSetRef::Document(stylesheets),
            sheet,
            None,
            self.style_shared_author_lock(),
        );
    }

    pub(crate) fn add_stylesheet_to_stylist(
        &self,
        stylesheet: Arc<Stylesheet>,
        before_stylesheet: Option<Arc<Stylesheet>>,
    ) {
        self.window
            .layout_mut()
            .add_stylesheet(stylesheet, before_stylesheet, None);
    }

    /// Remove a stylesheet owned by `owner` from the list of document sheets.
    #[cfg_attr(crown, expect(crown::unrooted_must_root))] // Owner needs to be rooted already necessarily.
    pub(crate) fn remove_stylesheet(&self, owner: StylesheetSource, stylesheet: &Arc<Stylesheet>) {
        if self.has_browsing_context() {
            self.window
                .layout_mut()
                .remove_stylesheet(stylesheet.clone());
        }

        DocumentOrShadowRoot::remove_stylesheet(
            owner,
            stylesheet,
            StylesheetSetRef::Document(&mut *self.stylesheets.borrow_mut()),
        )
    }

    pub(crate) fn get_elements_with_id(
        &self,
        cx: &mut JSContext,
        id: &Atom,
    ) -> Ref<'_, [Dom<Element>]> {
        self.id_map.get_all(cx.no_gc(), self.upcast(), id)
    }

    pub(crate) fn get_elements_with_name(
        &self,
        cx: &mut JSContext,
        name: &Atom,
    ) -> Ref<'_, [Dom<Element>]> {
        self.name_map.get_all(cx.no_gc(), self.upcast(), name)
    }

    pub(crate) fn drain_pending_restyles(
        &self,
        no_gc: &NoGC,
    ) -> Vec<(TrustedNodeAddress, PendingRestyle)> {
        self.pending_restyles
            .borrow_mut()
            .drain()
            .filter_map(|(element, restyle)| {
                let node = element.upcast::<Node>();
                if !node.get_flag(NodeFlags::IS_CONNECTED) {
                    return None;
                }
                element.note_dirty_descendants(no_gc);
                Some((node.to_trusted_node_address(), restyle.0))
            })
            .collect()
    }

    pub(crate) fn advance_animation_timeline_for_testing(&self, delta: TimeDuration) {
        self.timeline.advance_specific(delta);
        let current_timeline_value = self.current_animation_timeline_value();
        self.animation_manager
            .update_for_new_timeline_value(&self.window, current_timeline_value);
    }

    pub(crate) fn maybe_mark_animating_nodes_as_dirty(&self, no_gc: &NoGC) {
        let current_timeline_value = self.current_animation_timeline_value();
        self.animation_manager
            .mark_animating_nodes_as_dirty(no_gc, current_timeline_value);
    }

    pub(crate) fn current_animation_timeline_value(&self) -> f64 {
        self.timeline
            .upcast::<AnimationTimeline>()
            .current_time_in_seconds()
    }

    pub(crate) fn animation_manager(&self) -> &AnimationManager {
        &self.animation_manager
    }

    /// The animations on elements, or `::before` and `::after` of them, that fulfill a condition.
    pub(crate) fn relevant_animations(
        &self,
        cx: &mut JSContext,
        condition: impl Fn(&Element, Option<PseudoElement>) -> bool,
    ) -> Vec<DomRoot<Animation>> {
        self.window.layout_reflow(cx, QueryMsg::CurrentCSSZoomQuery);
        let now = self.current_animation_timeline_value();
        self.animation_manager
            .relevant_animations(cx, &self.window, now, condition)
    }

    /// The object for the animation or transition of a stylesheet that an event is about.
    pub(crate) fn animation_of_event(
        &self,
        cx: &mut JSContext,
        target: &EventTarget,
        id: u64,
    ) -> Option<DomRoot<Animation>> {
        self.animation_manager
            .animation_of_event(cx, &self.window, target, id)
    }

    pub(crate) fn update_animations_post_reflow(&self, layout_was_deferred: bool) {
        let current_timeline_value = self.current_animation_timeline_value();
        self.animation_manager.do_post_reflow_update(
            &self.window,
            current_timeline_value,
            layout_was_deferred,
        );
    }

    pub(crate) fn cancel_animations_for_node(&self, node: &Node) {
        self.animation_manager.cancel_animations_for_node(node);
    }

    /// Clear style and layout data on this [`Node`] and all descendants. This is used to clean
    /// up the data when a [`Node`] becomes detached from the flat tree. Note that this
    /// operates on shadow-including descendants.
    pub(crate) fn remove_style_and_layout_data_from_subtree(
        &self,
        no_gc: &NoGC,
        subtree_root: &Node,
    ) {
        for node in subtree_root.traverse_preorder_unrooted(no_gc, ShadowIncluding::Yes) {
            self.clean_up_style_and_layout_data_for_node(&node);
        }
    }

    pub(crate) fn clean_up_style_and_layout_data_for_node(&self, node: &Node) {
        node.clear_layout_data();
        if let Some(element) = node.downcast::<Element>() {
            element.clean_up_style_data();

            // If this element no longer has any layout or style data, nothing underneath it
            // can either, and it no longer needs to serve as a layout root. This method is
            // generally called when a node is leaving the flat tree and no longer takes part
            // in layout.
            if self.dirty_root == Some(element) {
                self.dirty_root.clear();
            }
        }

        node.set_flag(NodeFlags::OVERLAPS_DOCUMENT_SELECTION, false);
        node.set_flag(NodeFlags::SELECTION_INHIBITED, false);
        node.set_flag(NodeFlags::HAS_DIRTY_DESCENDANTS, false);
    }

    /// An implementation of <https://drafts.csswg.org/web-animations-1/#update-animations-and-send-events>.
    pub(crate) fn update_animations_and_send_events(&self, cx: &mut CurrentRealm) {
        // Only update the time if it isn't being managed by a test.
        if !self.layout_animations_test_enabled {
            self.timeline.update(self.window());
        }

        // > 1. Update the current time of all timelines associated with doc passing now
        // > as the timestamp.
        // > 2. Remove replaced animations for doc.
        //
        // We still want to update the animations, because our timeline
        // value might have been advanced previously via the TestBinding.
        let current_timeline_value = self.current_animation_timeline_value();
        self.animation_manager.update_progress_timelines(
            cx.no_gc(),
            &self.window,
            current_timeline_value,
        );
        self.animation_manager
            .update_for_new_timeline_value(&self.window, current_timeline_value);
        self.maybe_mark_animating_nodes_as_dirty(cx.no_gc());
        self.animation_manager
            .update_drawings(cx, &self.window, current_timeline_value);

        // > 3. Perform a microtask checkpoint.
        self.window().perform_a_microtask_checkpoint(cx);

        // Steps 4 through 7 occur inside `send_pending_events().`
        self.animation_manager()
            .send_pending_events(self.window(), cx);
    }

    pub(crate) fn set_has_pending_animated_image_update(&self) {
        self.has_pending_animated_image_update.set(true);
    }

    /// <https://html.spec.whatwg.org/multipage/#shared-declarative-refresh-steps>
    pub(crate) fn shared_declarative_refresh_steps(&self, content: &[u8], from_meta_element: bool) {
        // 1. If document's will declaratively refresh is true, then return.
        if self.will_declaratively_refresh() {
            return;
        }

        // 2-11 Parsing
        static REFRESH_REGEX: LazyLock<Regex> = LazyLock::new(|| {
            // s flag is used to match . on newlines since the only places we use . in the
            // regex is to go "to end of the string"
            // (?s-u:.) is used to consume invalid unicode bytes
            Regex::new(
                r#"(?xs)
                    ^
                    \s* # 3
                    ((?<time>[0-9]+)|\.) # 5-6
                    [0-9.]* # 8
                    (
                        (
                            (\s*;|\s*,|\s) # 10.3
                            \s* # 10.4
                        )
                        (
                            (
                                (U|u)(R|r)(L|l) # 11.2-11.4
                                \s*=\s* # 11.5-11.7
                            )?
                        ('(?<url1>[^']*)'(?s-u:.)*|"(?<url2>[^"]*)"(?s-u:.)*|['"]?(?<url3>(?s-u:.)*)) # 11.8 - 11.10
                        |
                        (?<url4>(?s-u:.)*)
                    )
                )?
                $
            "#,
            )
            .unwrap()
        });

        // 9. Let urlRecord be document's URL.
        let mut url_record = self.url();
        let captures = if let Some(captures) = REFRESH_REGEX.captures(content) {
            captures
        } else {
            return;
        };
        let time = if let Some(time_string) = captures.name("time") {
            u64::from_str(&String::from_utf8_lossy(time_string.as_bytes())).unwrap_or(0)
        } else {
            0
        };
        let captured_url = captures.name("url1").or(captures
            .name("url2")
            .or(captures.name("url3").or(captures.name("url4"))));

        // 11.11 Parse: Set urlRecord to the result of encoding-parsing a URL given urlString, relative to document.
        if let Some(url_match) = captured_url {
            url_record = if let Ok(url) = ServoUrl::parse_with_base(
                Some(&url_record),
                &String::from_utf8_lossy(url_match.as_bytes()),
            ) {
                info!("Refresh to {}", url.debug_compact());
                url
            } else {
                // 11.12 If urlRecord is failure, then return.
                return;
            };
            // 11.13 If urlRecord's scheme is "javascript", then return.
            if url_record.scheme() == "javascript" {
                return;
            }
        }
        // 12. Set document's will declaratively refresh to true.
        if self.completely_loaded() {
            self.window.as_global_scope().schedule_callback(
                OneshotTimerCallback::RefreshRedirectDue(RefreshRedirectDue {
                    url: url_record,
                    from_meta_element,
                }),
                Duration::from_secs(time),
            );
            self.set_declarative_refresh(DeclarativeRefresh::CreatedAfterLoad);
        } else {
            self.set_declarative_refresh(DeclarativeRefresh::PendingLoad {
                url: url_record,
                time,
                from_meta_element,
            });
        }
    }

    pub(crate) fn will_declaratively_refresh(&self) -> bool {
        self.declarative_refresh.borrow().is_some()
    }

    pub(crate) fn set_declarative_refresh(&self, refresh: DeclarativeRefresh) {
        *self.declarative_refresh.borrow_mut() = Some(refresh);
    }

    /// <https://html.spec.whatwg.org/multipage/#visibility-state>
    fn update_visibility_state(
        &self,
        cx: &mut JSContext,
        visibility_state: DocumentVisibilityState,
    ) {
        // Step 1 If document's visibility state equals visibilityState, then return.
        if self.visibility_state.get() == visibility_state {
            return;
        }
        // Step 2 Set document's visibility state to visibilityState.
        self.visibility_state.set(visibility_state);
        // Step 3 Queue a new VisibilityStateEntry whose visibility state is visibilityState and whose timestamp is
        // the current high resolution time given document's relevant global object.
        let entry = VisibilityStateEntry::new(
            cx,
            &self.global(),
            visibility_state,
            CrossProcessInstant::now(),
        );
        self.window
            .Performance(cx)
            .queue_entry(entry.upcast::<PerformanceEntry>());

        // Step 4 Run the screen orientation change steps with document.
        // TODO ScreenOrientation hasn't implemented yet

        // Step 5 Run the view transition page visibility change steps with document.
        if visibility_state == DocumentVisibilityState::Hidden &&
            let Some(transition) = self.active_view_transition()
        {
            let transition = Trusted::new(&*transition);
            self.owner_global()
                .task_manager()
                .dom_manipulation_task_source()
                .queue(task!(skip_view_transition_of_hidden_page: move |cx| {
                    let transition = transition.root();
                    if transition.global().as_window().Document().Hidden() {
                        transition.page_is_hidden(cx);
                    }
                }));
        }

        // Step 6 Run any page visibility change steps which may be defined in other specifications, with visibility
        // state and document. Any other specs' visibility steps will go here.

        // <https://w3c.github.io/screen-wake-lock/#handling-document-loss-of-visibility>
        if visibility_state == DocumentVisibilityState::Hidden {
            let locks: Vec<_> = self.wake_locks.borrow().iter().map(|it| it.as_rooted()).collect();
            for lock in locks {
                lock.let_go(cx);
            }
        }
        self.update_screen();

        // <https://www.w3.org/TR/geolocation/#dfn-request-a-position>
        // Position requests made while the document was hidden resume once it becomes visible.
        if let Some(geolocation) = self.window.maybe_geolocation() {
            geolocation.handle_visibility_change(visibility_state);
        }

        // <https://www.w3.org/TR/gamepad/#handling-visibility-change>
        #[cfg(feature = "gamepad")]
        if visibility_state == DocumentVisibilityState::Hidden {
            self.window
                .Navigator(cx)
                .GetGamepads(cx)
                .unwrap_or_default()
                .iter_mut()
                .for_each(|gamepad| {
                    if let Some(g) = gamepad {
                        g.vibration_actuator().handle_visibility_change();
                    }
                });
        }

        // Step 7 Fire an event named visibilitychange at document, with its bubbles attribute initialized to true.
        self.upcast::<EventTarget>()
            .fire_bubbling_event(cx, atom!("visibilitychange"));
    }

    /// Added for Sanderling: the document is made in a tab that is hidden. Nobody can have heard of
    /// another state, so there is no event.
    ///
    /// Pages that extensions keep behind the scenes stay visible for themselves.
    pub(crate) fn start_in_hidden_tab(&self) {
        if self.url().scheme() == "chrome-extension" {
            return;
        }
        self.is_tab_hidden.set(true);
        self.visibility_state.set(DocumentVisibilityState::Hidden);
    }

    pub(crate) fn is_tab_hidden(&self) -> bool {
        self.is_tab_hidden.get()
    }

    /// Added for Sanderling: the tab has been hidden or shown.
    ///
    /// <https://html.spec.whatwg.org/multipage/#system-visibility-state>
    pub(crate) fn set_tab_hidden(&self, is_hidden: bool) {
        if self.is_tab_hidden.get() == is_hidden ||
            (is_hidden && self.window.is_extension_page_never_shown())
        {
            return;
        }
        self.is_tab_hidden.set(is_hidden);
        // One that has been left is hidden already, and learns the rest when it is back.
        if !self.is_fully_active() {
            return;
        }
        let document = Trusted::new(self);
        self.owner_global()
            .task_manager()
            .user_interaction_task_source()
            .queue(task!(update_visibility_state: move |cx| {
                let document = document.root();
                if document.is_fully_active() {
                    document.follow_tab_visibility(cx);
                }
            }));
    }

    /// Added for Sanderling: the page was loaded before anybody had opened it, and is opened now.
    ///
    /// <https://wicg.github.io/nav-speculation/prerendering.html#prerendering-browsing-context-activate>
    pub(crate) fn has_been_opened(&self, cx: &mut JSContext) {
        self.window.has_been_opened();
        let iframes: Vec<_> = self
            .iframes()
            .iter()
            .map(|iframe| DomRoot::from_ref(&*iframe))
            .collect();
        for iframe in iframes {
            iframe.has_been_opened(cx);
        }
        // After `set_tab_hidden`, so that it is visible then.
        let document = Trusted::new(self);
        self.owner_global()
            .task_manager()
            .user_interaction_task_source()
            .queue(task!(fire_prerenderingchange: move |cx| {
                document
                    .root()
                    .upcast::<EventTarget>()
                    .fire_bubbling_event(cx, atom!("prerenderingchange"));
            }));
    }

    fn follow_tab_visibility(&self, cx: &mut JSContext) {
        let state = if self.is_tab_hidden.get() {
            DocumentVisibilityState::Hidden
        } else {
            DocumentVisibilityState::Visible
        };
        let playing: Vec<DomRoot<HTMLMediaElement>> = self
            .active_media_elements
            .borrow()
            .iter()
            .map(|element| DomRoot::from_ref(&**element))
            .collect();
        for element in &playing {
            element.follow_tab_visibility();
        }
        self.update_visibility_state(cx, state);
    }

    /// <https://html.spec.whatwg.org/multipage/#is-initial-about:blank>
    pub(crate) fn is_initial_about_blank(&self) -> bool {
        self.is_initial_about_blank.get()
    }

    /// <https://dom.spec.whatwg.org/#document-allow-declarative-shadow-roots>
    pub(crate) fn allow_declarative_shadow_roots(&self) -> bool {
        self.allow_declarative_shadow_roots.get()
    }

    pub(crate) fn is_for_parsed_fragment(&self) -> bool {
        self.is_for_parsed_fragment.get()
    }

    pub(crate) fn set_is_for_parsed_fragment(&self) {
        self.is_for_parsed_fragment.set(true);
    }

    pub(crate) fn has_trustworthy_ancestor_origin(&self) -> bool {
        self.has_trustworthy_ancestor_origin.get()
    }

    pub(crate) fn has_trustworthy_ancestor_or_current_origin(&self) -> bool {
        self.has_trustworthy_ancestor_origin.get() ||
            self.origin().immutable().is_potentially_trustworthy()
    }

    /// <https://html.spec.whatwg.org/multipage/#concept-environment-top-level-origin>
    pub(crate) fn top_level_origin(&self) -> Option<ImmutableOrigin> {
        if self.window().is_top_level() {
            Some(self.origin().immutable().clone())
        } else if let Some(top_level_document) = self.window().top_level_document_if_local() {
            Some(top_level_document.origin().immutable().clone())
        } else if let Ok(ancestor_origins) = self.internal_ancestor_origin_objects_list.try_borrow()
        {
            ancestor_origins
                .as_ref()
                .and_then(|ancestors| ancestors.last().cloned())
        } else {
            None
        }
    }

    /// <https://fetch.spec.whatwg.org/#determine-the-network-partition-key>
    pub(crate) fn determine_the_network_partition_key(&self) -> Option<Site> {
        // Step 1. Let topLevelOrigin be environment’s top-level origin.
        let top_level_origin = self.top_level_origin();

        // Step 2. If topLevelOrigin is null, then set topLevelOrigin to environment’s
        // top-level creation URL’s origin.
        let top_level_origin = top_level_origin.or_else(|| {
            self.window()
                .as_global_scope()
                .top_level_creation_url()
                .map(|url| url.origin())
        });

        // Step 3. Assert: topLevelOrigin is an origin.
        let top_level_origin = top_level_origin.expect("topLevelOrigin must be an origin");

        // Step 4. Let topLevelSite be the result of obtaining a site, given topLevelOrigin.
        let top_level_site = Site::from_origin(&top_level_origin);

        // Step 5. Let secondKey be null or an implementation-defined value.
        //
        // We choose to do nothing here

        // Step 6. Return (topLevelSite, secondKey).
        Some(top_level_site)
    }

    pub(crate) fn highlight_dom_node(&self, node: Option<&Node>) {
        self.highlighted_dom_node.set(node);
        self.add_restyle_reason(RestyleReason::HighlightedDOMNodeChanged);
    }

    pub(crate) fn highlighted_dom_node(&self) -> Option<DomRoot<Node>> {
        self.highlighted_dom_node.get()
    }

    pub(crate) fn custom_element_reaction_stack(&self) -> Rc<CustomElementReactionStack> {
        self.custom_element_reaction_stack.clone()
    }

    pub(crate) fn active_sandboxing_flag_set(&self) -> SandboxingFlagSet {
        self.active_sandboxing_flag_set.get()
    }

    pub(crate) fn has_active_sandboxing_flag(&self, flag: SandboxingFlagSet) -> bool {
        self.active_sandboxing_flag_set.get().contains(flag)
    }

    pub(crate) fn set_active_sandboxing_flag_set(&self, flags: SandboxingFlagSet) {
        self.active_sandboxing_flag_set.set(flags)
    }

    pub(crate) fn creation_sandboxing_flag_set(&self) -> SandboxingFlagSet {
        self.creation_sandboxing_flag_set.get()
    }

    pub(crate) fn creation_sandboxing_flag_set_considering_parent_iframe(
        &self,
    ) -> SandboxingFlagSet {
        self.window()
            .window_proxy()
            .frame_element()
            .and_then(|element| element.downcast::<HTMLIFrameElement>())
            .map(HTMLIFrameElement::sandboxing_flag_set)
            .unwrap_or_else(|| self.creation_sandboxing_flag_set())
    }

    pub(crate) fn viewport_scrolling_box(
        &self,
        cx: &mut JSContext,
        flags: ScrollContainerQueryFlags,
    ) -> Option<ScrollingBox> {
        // Changed for Sanderling: Servo ended the page if there was none, but pages that are being
        // left have no layout any more, and scripts can still scroll them.
        self.window().scrolling_box_query(cx, None, flags)
    }

    pub(crate) fn notify_embedder_favicon(&self) {
        if !self.window.is_top_level() {
            return;
        }
        self.send_to_embedder(EmbedderMsg::SetFavicon(
            self.webview_id(),
            self.favicon.borrow().clone(),
        ));
    }

    pub(crate) fn set_favicon(&self, favicon: Image) {
        *self.favicon.borrow_mut() = Some(favicon);
        self.notify_embedder_favicon();
    }

    pub(crate) fn favicon(&self) -> Option<Image> {
        self.favicon.borrow().clone()
    }

    pub(crate) fn ever_had_favicon_link(&self) -> bool {
        self.ever_had_favicon_link.get()
    }

    pub(crate) fn set_ever_had_favicon_link(&self, value: bool) {
        self.ever_had_favicon_link.set(value);
    }

    pub(crate) fn spelling(&self) -> &Spelling {
        &self.spelling
    }

    pub(crate) fn edit_history(&self) -> &DomRefCell<EditHistory> {
        &self.edit_history
    }

    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    pub(crate) fn set_composition(&self, composition: Option<Composition>) {
        *self.composition.borrow_mut() = composition;
    }

    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    pub(crate) fn take_composition(&self) -> Option<(DomRoot<Node>, u32, u32)> {
        let composition = self.composition.borrow_mut().take()?;
        Some(composition.rooted())
    }

    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    pub(crate) fn set_caret_column(&self, column: Option<Column>) {
        *self.caret_column.borrow_mut() = column;
    }

    /// The column that the caret should keep, if it still is where it was moved to.
    pub(crate) fn caret_column(&self, node: &Node, offset: u32) -> Option<app_units::Au> {
        self.caret_column.borrow().as_ref()?.at(node, offset)
    }

    /// <https://w3c.github.io/editing/docs/execCommand/#state-override>
    pub(crate) fn state_override(&self, command_name: &CommandName) -> Option<bool> {
        self.state_override.borrow().get(command_name).copied()
    }

    /// <https://w3c.github.io/editing/docs/execCommand/#state-override>
    pub(crate) fn set_state_override(&self, command_name: CommandName, state: Option<bool>) {
        if let Some(state) = state {
            self.state_override.borrow_mut().insert(command_name, state);
        } else {
            // Sanderling: Servo removed the value instead.
            self.state_override.borrow_mut().remove(&command_name);
        }
    }

    /// <https://w3c.github.io/editing/docs/execCommand/#value-override>
    pub(crate) fn value_override(&self, command_name: &CommandName) -> Option<DOMString> {
        self.value_override.borrow().get(command_name).cloned()
    }

    /// <https://w3c.github.io/editing/docs/execCommand/#value-override>
    pub(crate) fn set_value_override(&self, command_name: CommandName, value: Option<DOMString>) {
        if let Some(value) = value {
            self.value_override.borrow_mut().insert(command_name, value);
        } else {
            self.value_override.borrow_mut().remove(&command_name);
        }
    }

    /// <https://w3c.github.io/editing/docs/execCommand/#value-override>
    /// and <https://w3c.github.io/editing/docs/execCommand/#state-override>
    pub(crate) fn clear_command_overrides(&self) {
        self.state_override.borrow_mut().clear();
        self.value_override.borrow_mut().clear();
        self.typing_in_link.set(false);
    }

    /// Sanderling: see the field.
    pub(crate) fn is_person_typing(&self) -> bool {
        self.is_person_typing.get()
    }

    /// Sanderling: see the field.
    pub(crate) fn set_person_typing(&self, value: bool) {
        self.is_person_typing.set(value);
    }

    /// Sanderling: see the field.
    /// Sanderling: Whether the format of the next text was chosen for the caret.
    pub(crate) fn has_overrides(&self) -> bool {
        !self.state_override.borrow().is_empty() || !self.value_override.borrow().is_empty()
    }

    pub(crate) fn is_in_design_mode(&self) -> bool {
        self.design_mode_enabled.get()
    }

    pub(crate) fn typing_in_link(&self) -> bool {
        self.typing_in_link.get()
    }

    /// Sanderling: see the field. It holds until the caret is moved.
    pub(crate) fn set_typing_in_link(&self, value: bool) {
        self.typing_in_link.set(value);
    }

    /// <https://w3c.github.io/editing/docs/execCommand/#default-single-line-container-name>
    pub(crate) fn default_single_line_container_name(&self) -> DefaultSingleLineContainerName {
        self.default_single_line_container_name.get()
    }

    /// <https://w3c.github.io/editing/docs/execCommand/#default-single-line-container-name>
    pub(crate) fn set_default_single_line_container_name(
        &self,
        value: DefaultSingleLineContainerName,
    ) {
        self.default_single_line_container_name.set(value)
    }

    /// <https://w3c.github.io/editing/docs/execCommand/#css-styling-flag>
    pub(crate) fn css_styling_flag(&self) -> bool {
        self.css_styling_flag.get()
    }

    /// <https://w3c.github.io/editing/docs/execCommand/#css-styling-flag>
    pub(crate) fn set_css_styling_flag(&self, value: bool) {
        self.css_styling_flag.set(value)
    }

    pub(crate) fn mute_iframe_load_flag(&self) -> bool {
        self.mute_iframe_load.get()
    }

    pub(crate) fn set_iframe_load_in_progress(&self, value: bool) {
        self.iframe_load_in_progress.set(value)
    }

    pub(crate) fn theme_override(&self) -> Option<Theme> {
        self.theme_override.get()
    }

    #[cfg(feature = "devtools")]
    pub(crate) fn set_theme_override(&self, new_theme: Option<Theme>) {
        self.theme_override.set(new_theme);
        self.window.refresh_theme();
    }

    pub(crate) fn default_language(&self) -> Option<String> {
        self.default_language.borrow().clone()
    }

    pub(crate) fn set_default_language(&self, new_language: Option<String>) {
        *self.default_language.borrow_mut() = new_language;
    }

    pub(crate) fn create_element(&self, cx: &mut JSContext, name: &str) -> DomRoot<Element> {
        let options = StringOrElementCreationOptions::String(DOMString::new());
        self.CreateElement(cx, name.into(), options)
            .expect("Must always be able to create element")
    }

    /// Queue `online` or `offline` events on this `Document`'s `Window` and on its
    /// dedicated workers.
    pub(crate) fn queue_online_offline_events(&self, online: bool) {
        let event_name = Atom::from(if online { "online" } else { "offline" });
        let window = self.window();
        let global_scope = window.as_global_scope();

        // From <https://html.spec.whatwg.org/multipage/#dom-navigator-online>:
        // > When the value that would be returned by the navigator.onLine attribute of a
        // > Window or WorkerGlobalScope global changes from true to false, the user agent
        // > must queue a global task on the networking task source given global to fire an
        // > event named offline at global.
        // >
        // > On the other hand, when the value that would be returned by the
        // > navigator.onLine attribute of a Window or WorkerGlobalScope global changes from
        // > false to true, the user agent must queue a global task on the networking task
        // > source given global to fire an event named online at the Window or
        // > WorkerGlobalScope object.
        global_scope
            .task_manager()
            .networking_task_source()
            .queue_simple_event(window.upcast::<EventTarget>(), event_name);
        global_scope.set_network_online_state_on_dedicated_workers(online);
    }
}

impl Document {
    pub(crate) fn active_view_transition(&self) -> Option<DomRoot<ViewTransition>> {
        self.active_view_transition.get()
    }

    /// The root element, which gets all input while a view transition waits for the page.
    pub(crate) fn root_while_rendering_is_suppressed(&self) -> Option<DomRoot<Element>> {
        self.active_view_transition()
            .filter(|transition| transition.suppresses_rendering())
            .and_then(|_| self.GetDocumentElement())
    }

    pub(crate) fn set_active_view_transition(&self, transition: Option<&ViewTransition>) {
        self.active_view_transition.set(transition);
        self.add_rendering_update_reason(RenderingUpdateReason::ViewTransition);
    }

    /// <https://html.spec.whatwg.org/multipage/#fire-the-pageswap-event>
    pub(crate) fn tell_of_next_page(
        &self,
        cx: &mut JSContext,
        activation: Option<&NavigationActivation>,
        transition: Option<&ViewTransition>,
    ) {
        if self.has_told_of_next_page.replace(true) || !self.wants_event(&atom!("pageswap")) {
            return;
        }
        let window = self.window();
        let event = PageSwapEvent::new(
            cx,
            window,
            atom!("pageswap"),
            false,
            false,
            activation,
            transition,
        );
        let event = event.upcast::<Event>();
        event.set_trusted(true);
        event.fire(cx, window.upcast());
    }

    pub(crate) fn note_that_it_stays(&self) {
        self.has_told_of_next_page.set(false);
    }

    pub(crate) fn has_told_of_next_page(&self) -> bool {
        self.has_told_of_next_page.get()
    }

    pub(crate) fn wants_event(&self, name: &Atom) -> bool {
        self.window().upcast::<EventTarget>().has_listeners_for(name)
    }

    pub(crate) fn has_been_revealed(&self) -> bool {
        self.has_been_revealed.get()
    }

    /// Whether the page could be painted now, if it has to be painted with all of its `head`.
    pub(crate) fn can_be_revealed(&self) -> bool {
        !self.window().layout_blocked() &&
            (self.GetBody().is_some() || self.ReadyState() != DocumentReadyState::Loading)
    }

    /// <https://html.spec.whatwg.org/multipage/#reveal>
    pub(crate) fn reveal(&self, cx: &mut JSContext, transition: Option<&ViewTransition>) {
        self.has_been_revealed.set(true);
        if !self.wants_event(&atom!("pagereveal")) {
            return;
        }
        let window = self.window();
        let event = PageRevealEvent::new(
            cx,
            window,
            atom!("pagereveal"),
            false,
            false,
            transition,
        );
        let event = event.upcast::<Event>();
        event.set_trusted(true);
        event.fire(cx, window.upcast());
    }

    pub(crate) fn add_transition_callback(&self, transition: &ViewTransition) {
        self.transition_callbacks
            .borrow_mut()
            .push(Dom::from_ref(transition));
    }

    /// <https://drafts.csswg.org/css-view-transitions-1/#flush-the-update-callback-queue>
    pub(crate) fn call_transition_callbacks(&self, cx: &mut JSContext) {
        let transitions: Vec<_> = self
            .transition_callbacks
            .take()
            .iter()
            .map(|transition| transition.as_rooted())
            .collect();
        for transition in transitions {
            transition.call_update_callback(cx);
        }
    }

    pub(crate) fn delete_transition_pictures_later(&self, keys: impl Iterator<Item = ImageKey>) {
        self.old_transition_pictures.borrow_mut().extend(keys);
    }

    /// The page will not be painted any more.
    pub(crate) fn leave_view_transition(&self, cx: &mut JSContext) {
        if let Some(transition) = self.active_view_transition() {
            transition.page_is_hidden(cx);
        }
        // It may have been left before it was ever shown.
        with_script_thread(|script_thread| {
            script_thread.drop_page_before(self.window().pipeline_id(), self.webview_id());
        });
        self.delete_old_transition_pictures();
    }

    /// The page has just been painted.
    pub(crate) fn delete_old_transition_pictures(&self) {
        if self.old_transition_pictures.borrow().is_empty() {
            return;
        }
        let updates: Vec<_> = self
            .old_transition_pictures
            .take()
            .into_iter()
            .map(ImageUpdate::DeleteSnapshot)
            .collect();
        self.window()
            .paint_api()
            .update_images(self.webview_id().into(), updates.into());
    }
}

impl DocumentMethods<crate::DomTypeHolder> for Document {
    /// <https://drafts.csswg.org/css-view-transitions-1/#dom-document-startviewtransition>
    fn StartViewTransition(
        &self,
        cx: &mut CurrentRealm,
        options: ViewTransitionUpdateCallbackOrStartViewTransitionOptions,
    ) -> DomRoot<ViewTransition> {
        ViewTransition::start(cx, self, options)
    }

    /// <https://drafts.csswg.org/css-view-transitions-2/#dom-document-activeviewtransition>
    fn GetActiveViewTransition(&self) -> Option<DomRoot<ViewTransition>> {
        self.active_view_transition()
    }

    /// <https://drafts.csswg.org/web-animations-1/#dom-documentorshadowroot-getanimations>
    fn GetAnimations(&self, cx: &mut JSContext) -> Vec<DomRoot<Animation>> {
        self.relevant_animations(cx, |target, _| target.upcast::<Node>().is_connected())
    }

    // https://html.spec.whatwg.org/multipage/#globaleventhandlers
    global_event_handlers!();

    // Added for Sanderling.
    // <https://wicg.github.io/nav-speculation/prerendering.html#dom-document-onprerenderingchange>
    event_handler!(
        prerenderingchange,
        GetOnprerenderingchange,
        SetOnprerenderingchange
    );

    // https://html.spec.whatwg.org/multipage/#handler-onvisibilitychange
    event_handler!(
        visibilitychange,
        GetOnvisibilitychange,
        SetOnvisibilitychange
    );

    // https://html.spec.whatwg.org/multipage/#handler-onreadystatechange
    event_handler!(
        readystatechange,
        GetOnreadystatechange,
        SetOnreadystatechange
    );

    // https://fullscreen.spec.whatwg.org/#handler-document-onfullscreenerror
    event_handler!(fullscreenerror, GetOnfullscreenerror, SetOnfullscreenerror);

    // https://fullscreen.spec.whatwg.org/#handler-document-onfullscreenchange
    event_handler!(
        fullscreenchange,
        GetOnfullscreenchange,
        SetOnfullscreenchange
    );

    /// <https://dom.spec.whatwg.org/#dom-document-document>
    fn Constructor(
        cx: &mut JSContext,
        window: &Window,
        proto: Option<HandleObject>,
    ) -> Fallible<DomRoot<Document>> {
        // The new Document() constructor steps are to set this’s origin to the origin of current global object’s associated Document. [HTML]
        let doc = window.Document();
        let docloader = DocumentLoader::new(&doc.loader());
        Ok(Document::new_with_proto(
            cx,
            window,
            proto,
            HasBrowsingContext::No,
            None,
            None,
            doc.origin().clone(),
            IsHTMLDocument::NonHTMLDocument,
            None,
            None,
            DocumentActivity::Inactive,
            docloader,
            None,
            None,
            false,
            doc.allow_declarative_shadow_roots(),
            Some(doc.insecure_requests_policy()),
            doc.has_trustworthy_ancestor_or_current_origin(),
            doc.custom_element_reaction_stack(),
            doc.active_sandboxing_flag_set.get(),
            doc.pipeline_id(),
            doc.image_cache(),
        ))
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-parsehtmlunsafe>
    fn ParseHTMLUnsafe(
        cx: &mut JSContext,
        window: &Window,
        s: TrustedHTMLOrString,
        options: ParseHTMLUnsafeOptionsOrTrustedHTMLParserOptions,
    ) -> Fallible<DomRoot<Self>> {
        // Step 1. Let compliantHTML be the result of invoking the
        // Get Trusted Type compliant string algorithm with TrustedHTML, the current global object,
        // html, "Document parseHTMLUnsafe", and "script".
        // Sanderling: and the same for the options.
        let (compliant_html, options) = UnvettedParserOptions::from(options).vet_with_html(
            cx,
            window.as_global_scope(),
            s,
            "Document parseHTMLUnsafe",
        )?;

        let url = window.get_url();
        let doc = window.Document();
        let loader = DocumentLoader::new(&doc.loader());

        let content_type = "text/html"
            .parse()
            .expect("Supported type is not a MIME type");
        // Step 2. Let document be a new Document, whose content type is "text/html".
        // Step 3. Set document's allow declarative shadow roots to true.
        let document = Document::new(
            cx,
            window,
            HasBrowsingContext::No,
            Some(ServoUrl::parse("about:blank").unwrap()),
            None,
            doc.origin().clone(),
            IsHTMLDocument::HTMLDocument,
            Some(content_type),
            None,
            DocumentActivity::Inactive,
            loader,
            None,
            None,
            false,
            true,
            Some(doc.insecure_requests_policy()),
            doc.has_trustworthy_ancestor_or_current_origin(),
            doc.custom_element_reaction_stack(),
            doc.creation_sandboxing_flag_set(),
            doc.pipeline_id(),
            doc.image_cache(),
        );
        // Steps 4 to 6.
        // Sanderling: a sanitizer needs the parser of streams, others are fastest with this one.
        if options.sanitizer.is_some() {
            parse_sanitized_document(cx, window, &document, compliant_html, &options, false)?;
        } else {
            ServoParser::parse_html_document(cx, &document, Some(compliant_html), url, None, None);
        }

        // Step 7. Return document.
        document.update_the_current_document_readiness(cx, DocumentReadyState::Complete);
        Ok(document)
    }

    /// <https://wicg.github.io/sanitizer-api/#dom-document-parsehtml>
    fn ParseHTML(
        cx: &mut JSContext,
        window: &Window,
        html: DOMString,
        options: &SetHTMLOptions,
    ) -> Fallible<DomRoot<Document>> {
        // Step 1. Let document be a new Document, whose content type is "text/html".
        // Step 2. Set document's allow declarative shadow roots to true.
        let doc = window.Document();
        let loader = DocumentLoader::new(&doc.loader());
        let content_type = "text/html"
            .parse()
            .expect("Supported type is not a MIME type");
        let document = Document::new(
            cx,
            window,
            HasBrowsingContext::No,
            Some(ServoUrl::parse("about:blank").unwrap()),
            None,
            doc.origin().clone(),
            IsHTMLDocument::HTMLDocument,
            Some(content_type),
            None,
            DocumentActivity::Inactive,
            loader,
            None,
            None,
            false,
            true,
            Some(doc.insecure_requests_policy()),
            doc.has_trustworthy_ancestor_or_current_origin(),
            doc.custom_element_reaction_stack(),
            doc.creation_sandboxing_flag_set(),
            doc.pipeline_id(),
            doc.image_cache(),
        );

        // Steps 3 to 5.
        parse_sanitized_document(cx, window, &document, html, &options.into(), true)?;
        document.update_the_current_document_readiness(cx, DocumentReadyState::Complete);

        // Step 6. Return document.
        Ok(document)
    }

    /// <https://drafts.csswg.org/cssom/#dom-document-stylesheets>
    fn StyleSheets(&self, cx: &mut JSContext) -> DomRoot<StyleSheetList> {
        self.stylesheet_list.or_init(|| {
            StyleSheetList::new(
                cx,
                &self.window,
                StyleSheetListOwner::Document(Dom::from_ref(self)),
            )
        })
    }

    /// <https://dom.spec.whatwg.org/#dom-document-implementation>
    fn Implementation(&self, cx: &mut JSContext) -> DomRoot<DOMImplementation> {
        self.implementation
            .or_init(|| DOMImplementation::new(cx, self))
    }

    /// <https://dom.spec.whatwg.org/#dom-document-url>
    fn URL(&self) -> USVString {
        USVString(String::from(self.url().as_str()))
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-activeelement>
    fn GetActiveElement(&self) -> Option<DomRoot<Element>> {
        self.document_or_shadow_root.active_element(self.upcast())
    }

    /// <https://dom.spec.whatwg.org/#dom-documentorshadowroot-customelementregistry>
    fn GetCustomElementRegistry(
        &self,
        cx: &mut JSContext,
    ) -> Option<DomRoot<CustomElementRegistry>> {
        self.registry_for_script(cx)
    }

    /// <https://html.spec.whatwg.org/multipage/#designMode>
    fn DesignMode(&self) -> DOMString {
        DOMString::from(if self.is_in_design_mode() { "on" } else { "off" })
    }

    /// <https://html.spec.whatwg.org/multipage/#designMode>
    fn SetDesignMode(&self, cx: &mut JSContext, value: DOMString) {
        let value = value.str().to_ascii_lowercase();
        if value == "off" {
            self.design_mode_enabled.set(false);
            return;
        }
        if value != "on" || self.design_mode_enabled.replace(true) {
            return;
        }
        // > Reset this's active range's start and end boundary points to be at the start of this.
        if let Some(selection) = self.GetSelection(cx) &&
            selection.RangeCount() > 0
        {
            let _ = selection.Collapse(cx, Some(self.upcast()), 0);
        }
        // > Run the focusing steps for this's document element, if non-null.
        //
        // It can't have the focus, so the document keeps it. Like other browsers, this doesn't take
        // the focus from another frame.
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-hasfocus>
    fn HasFocus(&self) -> bool {
        // <https://html.spec.whatwg.org/multipage/#has-focus-steps>
        //
        // > The has focus steps, given a `Document` object `target`, are as
        // > follows:
        // >
        // > 1. If `target`'s browsing context's top-level browsing context does
        // >    not have system focus, then return false.
        if !self.window().webview_state().has_system_focus.get() {
            return false;
        }

        // > 2. Let `candidate` be `target`'s browsing context's top-level
        // >    browsing context's active document.
        // >
        // > 3. While true:
        // >
        // >    3.1. If `candidate` is target, then return true.
        // >
        // >    3.2. If the focused area of `candidate` is a browsing context
        // >         container with a non-null nested browsing context, then set
        // >         `candidate` to the active document of that browsing context
        // >         container's nested browsing context.
        // >
        // >    3.3. Otherwise, return false.
        if self.window().parent_info().is_none() {
            // 2 → 3 → (3.1 || ⋯ → 3.3)
            self.is_fully_active()
        } else {
            // 2 → 3 → 3.2 → (⋯ → 3.1 || ⋯ → 3.3)
            self.is_fully_active() && self.focus_handler.has_focus()
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-domain>
    fn Domain(&self) -> DOMString {
        // Step 1. Let effectiveDomain be this's origin's effective domain.
        match self.origin().effective_domain() {
            // Step 2. If effectiveDomain is null, then return the empty string.
            None => DOMString::new(),
            // Step 3. Return effectiveDomain, serialized.
            Some(Host::Domain(domain)) => DOMString::from(domain),
            Some(host) => DOMString::from(host.to_string()),
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-domain>
    fn SetDomain(&self, value: DOMString) -> ErrorResult {
        // Step 1. If this's browsing context is null, then throw a "SecurityError" DOMException.
        if !self.has_browsing_context {
            return Err(Error::Security(Some(
                "Document has no browsing context".into(),
            )));
        }

        // Step 2. If this Document object's active sandboxing flag set has its sandboxed
        // document.domain browsing context flag set, then throw a "SecurityError" DOMException.
        if self.has_active_sandboxing_flag(
            SandboxingFlagSet::SANDBOXED_DOCUMENT_DOMAIN_BROWSING_CONTEXT_FLAG,
        ) {
            return Err(Error::Security(Some(
                "Sandboxed document cannot set its domain".into(),
            )));
        }

        // Step 3. Let effectiveDomain be this's origin's effective domain.
        let effective_domain = match self.origin().effective_domain() {
            Some(effective_domain) => effective_domain,
            // Step 4. If effectiveDomain is null, then throw a "SecurityError" DOMException.
            None => return Err(Error::Security(Some("Document's origin is opaque".into()))),
        };

        // Step 5. If the given value is not a registrable domain suffix of and is not equal to effectiveDomain, then throw a "SecurityError" DOMException.
        let host =
            match get_registrable_domain_suffix_of_or_is_equal_to(&value.str(), effective_domain) {
                None => return Err(Error::Security(Some("Provided domain is not a registrable domain suffix and is not equal to document's effective domain".into()))),
                Some(host) => host,
            };

        // Step 6. If the surrounding agent's agent cluster's is origin-keyed is true, then return.
        // The document asked for an origin-keyed agent cluster with `Origin-Agent-Cluster: ?1`, so
        // document.domain must not relax the origin and a cross-subdomain DOM access stays blocked.
        if self.origin_keyed.get() {
            return Ok(());
        }

        // Step 7. Set this's origin's domain to the result of parsing the given value.
        self.origin().set_domain(host);

        Ok(())
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-referrer>
    fn Referrer(&self) -> DOMString {
        match self.referrer {
            Some(ref referrer) => DOMString::from(referrer.to_string()),
            None => DOMString::new(),
        }
    }

    /// <https://dom.spec.whatwg.org/#dom-document-documenturi>
    fn DocumentURI(&self) -> USVString {
        self.URL()
    }

    /// <https://dom.spec.whatwg.org/#dom-document-compatmode>
    fn CompatMode(&self) -> DOMString {
        DOMString::from(match self.quirks_mode.get() {
            QuirksMode::LimitedQuirks | QuirksMode::NoQuirks => "CSS1Compat",
            QuirksMode::Quirks => "BackCompat",
        })
    }

    /// <https://dom.spec.whatwg.org/#dom-document-characterset>
    fn CharacterSet(&self) -> DOMString {
        DOMString::from_static(self.encoding.get().name())
    }

    /// <https://dom.spec.whatwg.org/#dom-document-charset>
    fn Charset(&self) -> DOMString {
        self.CharacterSet()
    }

    /// <https://dom.spec.whatwg.org/#dom-document-inputencoding>
    fn InputEncoding(&self) -> DOMString {
        self.CharacterSet()
    }

    /// <https://dom.spec.whatwg.org/#dom-document-content_type>
    fn ContentType(&self) -> DOMString {
        DOMString::from(format!(
            "{}/{}",
            self.content_type.type_, self.content_type.subtype
        ))
    }

    /// <https://dom.spec.whatwg.org/#dom-document-doctype>
    fn GetDoctype(&self) -> Option<DomRoot<DocumentType>> {
        self.upcast::<Node>().children().find_map(DomRoot::downcast)
    }

    /// <https://dom.spec.whatwg.org/#dom-document-documentelement>
    fn GetDocumentElement(&self) -> Option<DomRoot<Element>> {
        self.upcast::<Node>().child_elements().next()
    }

    /// <https://svgwg.org/svg2-draft/struct.html#__svg__Document__rootElement>
    fn GetRootElement(&self) -> Option<DomRoot<SVGSVGElement>> {
        self.GetDocumentElement().and_then(DomRoot::downcast)
    }

    /// <https://dom.spec.whatwg.org/#dom-document-getelementsbytagname>
    fn GetElementsByTagName(
        &self,
        cx: &mut JSContext,
        qualified_name: DOMString,
    ) -> DomRoot<HTMLCollection> {
        let qualified_name = LocalName::from(qualified_name);
        if let Some(entry) = self.tag_map.borrow_mut().get(&qualified_name) {
            return DomRoot::from_ref(entry);
        }
        let result = HTMLCollection::by_qualified_name(
            cx,
            &self.window,
            self.upcast(),
            qualified_name.clone(),
        );
        self.tag_map
            .borrow_mut()
            .insert(qualified_name, Dom::from_ref(&*result));
        result
    }

    /// <https://dom.spec.whatwg.org/#dom-document-getelementsbytagnamens>
    fn GetElementsByTagNameNS(
        &self,
        cx: &mut JSContext,
        maybe_ns: Option<DOMString>,
        tag_name: DOMString,
    ) -> DomRoot<HTMLCollection> {
        let ns = namespace_from_domstring(maybe_ns);
        let local = LocalName::from(tag_name);
        let qname = QualName::new(None, ns, local);
        if let Some(collection) = self.tagns_map.borrow().get(&qname) {
            return DomRoot::from_ref(collection);
        }
        let result =
            HTMLCollection::by_qual_tag_name(cx, &self.window, self.upcast(), qname.clone());
        self.tagns_map
            .borrow_mut()
            .insert(qname, Dom::from_ref(&*result));
        result
    }

    /// <https://dom.spec.whatwg.org/#dom-document-getelementsbyclassname>
    fn GetElementsByClassName(
        &self,
        cx: &mut JSContext,
        classes: DOMString,
    ) -> DomRoot<HTMLCollection> {
        let class_atoms: Vec<Atom> = split_html_space_chars(&classes.str())
            .map(Atom::from)
            .collect();
        if let Some(collection) = self.classes_map.borrow().get(&class_atoms) {
            return DomRoot::from_ref(collection);
        }
        let result = HTMLCollection::by_atomic_class_name(
            cx,
            &self.window,
            self.upcast(),
            class_atoms.clone(),
        );
        self.classes_map
            .borrow_mut()
            .insert(class_atoms, Dom::from_ref(&*result));
        result
    }

    /// <https://dom.spec.whatwg.org/#dom-nonelementparentnode-getelementbyid>
    fn GetElementById(
        &self,
        cx: &js::context::JSContext,
        id: DOMString,
    ) -> Option<DomRoot<Element>> {
        self.get_element_by_id(cx, &Atom::from(id))
    }

    /// <https://dom.spec.whatwg.org/#dom-document-createelement>
    fn CreateElement(
        &self,
        cx: &mut JSContext,
        mut local_name: DOMString,
        options: StringOrElementCreationOptions,
    ) -> Fallible<DomRoot<Element>> {
        // Step 1. If localName is not a valid element local name, then throw an "InvalidCharacterError" DOMException.
        if !is_valid_element_local_name(&local_name.str()) {
            return Err(Error::InvalidCharacter(Some(
                "Provided element local name is invalid".into(),
            )));
        }

        // Step 2. If this is an HTML document, then set localName to localName in ASCII lowercase.
        if self.is_html_document {
            local_name.make_ascii_lowercase();
        }

        // Step 4. Let namespace be the HTML namespace, if this is an HTML document or this’s content type is "application/xhtml+xml"; otherwise null.
        let ns = if self.is_html_document || self.is_xhtml_document() {
            ns!(html)
        } else {
            ns!()
        };
        let name = QualName::new(None, ns, LocalName::from(local_name));

        let (is, registry) = match options {
            StringOrElementCreationOptions::String(_) => (None, None),
            StringOrElementCreationOptions::ElementCreationOptions(options) => (
                options.is.as_ref().map(LocalName::from),
                self.registry_from_option(&options.customElementRegistry)?,
            ),
        };
        Ok(create_element_for(
            cx,
            name,
            is,
            self,
            ElementCreator::ScriptCreated,
            CustomElementCreationMode::Synchronous,
            None,
            registry,
        ))
    }

    /// <https://dom.spec.whatwg.org/#dom-document-createelementns>
    fn CreateElementNS(
        &self,
        cx: &mut JSContext,
        namespace: Option<DOMString>,
        qualified_name: DOMString,
        options: StringOrElementCreationOptions,
    ) -> Fallible<DomRoot<Element>> {
        // Step 1. Let (namespace, prefix, localName) be the result of
        //      validating and extracting namespace and qualifiedName given "element".
        let context = domname::Context::Element;
        let (namespace, prefix, local_name) =
            domname::validate_and_extract(namespace, &qualified_name, context)?;

        // Step 2. Let is be null.
        // Step 3. If options is a dictionary and options["is"] exists, then set is to it.
        let name = QualName::new(prefix, namespace, local_name);
        let (is, registry) = match options {
            StringOrElementCreationOptions::String(_) => (None, None),
            StringOrElementCreationOptions::ElementCreationOptions(options) => (
                options.is.as_ref().map(LocalName::from),
                self.registry_from_option(&options.customElementRegistry)?,
            ),
        };

        // Step 4. Return the result of creating an element given document, localName, namespace, prefix, is, and true.
        Ok(create_element_for(
            cx,
            name,
            is,
            self,
            ElementCreator::ScriptCreated,
            CustomElementCreationMode::Synchronous,
            None,
            registry,
        ))
    }

    /// <https://dom.spec.whatwg.org/#dom-document-createattribute>
    fn CreateAttribute(
        &self,
        cx: &mut JSContext,
        mut local_name: DOMString,
    ) -> Fallible<DomRoot<Attr>> {
        // Step 1. If localName is not a valid attribute local name, then throw an "InvalidCharacterError" DOMException
        if !is_valid_attribute_local_name(&local_name.str()) {
            return Err(Error::InvalidCharacter(Some(
                "Provided local name is invalid".into(),
            )));
        }

        // Step 2. If this is an HTML document, then set localName to localName in ASCII lowercase.
        if self.is_html_document {
            local_name.make_ascii_lowercase();
        }
        let name = LocalName::from(local_name);
        let value = AttrValue::String(String::new());

        Ok(Attr::new(
            cx,
            self,
            name.clone(),
            value,
            name,
            ns!(),
            None,
            None,
        ))
    }

    /// <https://dom.spec.whatwg.org/#dom-document-createattributens>
    fn CreateAttributeNS(
        &self,
        cx: &mut JSContext,
        namespace: Option<DOMString>,
        qualified_name: DOMString,
    ) -> Fallible<DomRoot<Attr>> {
        // Step 1. Let (namespace, prefix, localName) be the result of validating and
        //      extracting namespace and qualifiedName given "attribute".
        let context = domname::Context::Attribute;
        let (namespace, prefix, local_name) =
            domname::validate_and_extract(namespace, &qualified_name, context)?;
        let value = AttrValue::String(String::new());
        let qualified_name = LocalName::from(qualified_name);
        Ok(Attr::new(
            cx,
            self,
            local_name,
            value,
            qualified_name,
            namespace,
            prefix,
            None,
        ))
    }

    /// <https://dom.spec.whatwg.org/#dom-document-createdocumentfragment>
    fn CreateDocumentFragment(&self, cx: &mut JSContext) -> DomRoot<DocumentFragment> {
        DocumentFragment::new(cx, self)
    }

    /// <https://dom.spec.whatwg.org/#dom-document-createtextnode>
    fn CreateTextNode(&self, cx: &mut JSContext, data: DOMString) -> DomRoot<Text> {
        Text::new(cx, data, self)
    }

    /// <https://dom.spec.whatwg.org/#dom-document-createcdatasection>
    fn CreateCDATASection(
        &self,
        cx: &mut JSContext,
        data: DOMString,
    ) -> Fallible<DomRoot<CDATASection>> {
        // Step 1
        if self.is_html_document {
            return Err(Error::NotSupported(Some(
                "Document must be an XML document".into(),
            )));
        }

        // Step 2
        if data.contains("]]>") {
            return Err(Error::InvalidCharacter(Some(
                "CDATA section cannot include `]]>`".into(),
            )));
        }

        // Step 3
        Ok(CDATASection::new(cx, data, self))
    }

    /// <https://dom.spec.whatwg.org/#dom-document-createcomment>
    fn CreateComment(&self, cx: &mut JSContext, data: DOMString) -> DomRoot<Comment> {
        Comment::new(cx, data, self, None)
    }

    /// <https://dom.spec.whatwg.org/#dom-document-createprocessinginstruction>
    fn CreateProcessingInstruction(
        &self,
        cx: &mut JSContext,
        target: DOMString,
        data: DOMString,
    ) -> Fallible<DomRoot<ProcessingInstruction>> {
        ProcessingInstruction::create(cx, target, data, self, None)
    }

    /// <https://dom.spec.whatwg.org/#dom-document-importnode>
    fn ImportNode(
        &self,
        cx: &mut JSContext,
        node: &Node,
        options: BooleanOrImportNodeOptions,
    ) -> Fallible<DomRoot<Node>> {
        // Step 1. If node is a document or shadow root, then throw a "NotSupportedError" DOMException.
        if node.is::<Document>() || node.is::<ShadowRoot>() {
            return Err(Error::NotSupported(Some(
                "Node cannot be a document or shadow root".into(),
            )));
        }
        // Step 2. Let subtree be false.
        let (subtree, registry) = match options {
            // Step 3. Let registry be null.
            // Step 4. If options is a boolean, then set subtree to options.
            BooleanOrImportNodeOptions::Boolean(boolean) => (boolean.into(), None),
            // Step 5. Otherwise:
            BooleanOrImportNodeOptions::ImportNodeOptions(options) => {
                // Step 5.1. Set subtree to the negation of options["selfOnly"].
                let subtree = (!options.selfOnly).into();
                // Step 5.2. If options["customElementRegistry"] exists, then set registry to it.
                let registry = options.customElementRegistry.as_ref().map(Dom::as_rooted);

                // Step 5.3. If registry's is scoped is false and registry is not
                // this's custom element registry, then throw a "NotSupportedError" DOMException.
                if registry.as_ref().is_some_and(|registry| {
                    // Changed for Sanderling: documents without a window have none.
                    !registry.is_scoped() &&
                        self.custom_element_registry().as_ref() != Some(registry)
                }) {
                    return Err(Error::NotSupported(Some(
                            "Imported customElementRegistry is not scoped and does not match existing registry.".into()
                        )));
                }
                (subtree, registry)
            },
        };
        // Step 6. If registry is null, then set registry to the
        // result of looking up a custom element registry given this.
        let registry = match registry {
            Some(registry) if registry.is_scoped() => RegistryState::Scoped(registry),
            _ => self.registry_state(),
        };

        // Step 7. Return the result of cloning a node given node with
        // document set to this, subtree set to subtree, and fallbackRegistry set to registry.
        Ok(Node::clone(cx, node, Some(self), subtree, &registry))
    }

    /// <https://dom.spec.whatwg.org/#dom-document-adoptnode>
    fn AdoptNode(&self, cx: &mut JSContext, node: &Node) -> Fallible<DomRoot<Node>> {
        // Step 1.
        if node.is::<Document>() {
            return Err(Error::NotSupported(Some(
                "Node cannot be a document".into(),
            )));
        }

        // Step 2.
        if node.is::<ShadowRoot>() {
            return Err(Error::HierarchyRequest(Some(
                "Node cannot be a shadow root".into(),
            )));
        }

        // Step 3.
        Node::adopt(cx, node, self);

        // Step 4.
        Ok(DomRoot::from_ref(node))
    }

    /// <https://dom.spec.whatwg.org/#dom-document-createevent>
    fn CreateEvent(
        &self,
        cx: &mut JSContext,
        mut interface: DOMString,
    ) -> Fallible<DomRoot<Event>> {
        interface.make_ascii_lowercase();
        match &*interface.str() {
            "beforeunloadevent" => Ok(DomRoot::upcast(BeforeUnloadEvent::new_uninitialized(
                cx,
                &self.window,
            ))),
            "compositionevent" => Ok(DomRoot::upcast(CompositionEvent::new_uninitialized(
                cx,
                &self.window,
            ))),
            "customevent" => Ok(DomRoot::upcast(CustomEvent::new_uninitialized(
                cx,
                self.window.upcast(),
            ))),
            // FIXME(#25136): devicemotionevent, deviceorientationevent
            // FIXME(#7529): dragevent
            "events" | "event" | "htmlevents" | "svgevents" => {
                Ok(Event::new_uninitialized(cx, self.window.upcast()))
            },
            "focusevent" => Ok(DomRoot::upcast(FocusEvent::new_uninitialized(
                cx,
                &self.window,
            ))),
            "hashchangeevent" => Ok(DomRoot::upcast(HashChangeEvent::new_uninitialized(
                cx,
                &self.window,
            ))),
            "keyboardevent" => Ok(DomRoot::upcast(KeyboardEvent::new_uninitialized(
                cx,
                &self.window,
            ))),
            "messageevent" => Ok(DomRoot::upcast(MessageEvent::new_uninitialized(
                cx,
                self.window.upcast(),
            ))),
            "mouseevent" | "mouseevents" => Ok(DomRoot::upcast(MouseEvent::new_uninitialized(
                cx,
                &self.window,
            ))),
            "storageevent" => Ok(DomRoot::upcast(StorageEvent::new_uninitialized(
                cx,
                &self.window,
                DOMString::new(),
            ))),
            "textevent" => Ok(DomRoot::upcast(TextEvent::new_uninitialized(
                cx,
                &self.window,
            ))),
            "touchevent" => {
                let touches = TouchList::new(cx, &self.window, &[]);
                let changed_touches = TouchList::new(cx, &self.window, &[]);
                let target_touches = TouchList::new(cx, &self.window, &[]);

                Ok(DomRoot::upcast(DomTouchEvent::new_uninitialized(
                    cx,
                    &self.window,
                    &touches,
                    &changed_touches,
                    &target_touches,
                )))
            },
            "uievent" | "uievents" => Ok(DomRoot::upcast(UIEvent::new_uninitialized(
                cx,
                &self.window,
            ))),
            _ => Err(Error::NotSupported(Some(
                "Interface is not supported".into(),
            ))),
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-lastmodified>
    fn LastModified(&self) -> DOMString {
        DOMString::from(self.last_modified.clone().unwrap_or_else(|| {
            ZonedDateTime::now()
                .strftime("%m/%d/%Y %H:%M:%S")
                .to_string()
        }))
    }

    /// <https://dom.spec.whatwg.org/#dom-document-createrange>
    fn CreateRange(&self, cx: &mut JSContext) -> DomRoot<Range> {
        Range::new_with_doc(cx, self, None)
    }

    /// <https://dom.spec.whatwg.org/#dom-document-createnodeiteratorroot-whattoshow-filter>
    fn CreateNodeIterator(
        &self,
        cx: &mut js::context::JSContext,
        root: &Node,
        what_to_show: u32,
        filter: Option<RootedCallback<NodeFilter>>,
    ) -> DomRoot<NodeIterator> {
        NodeIterator::new(cx, self, root, what_to_show, filter)
    }

    /// <https://dom.spec.whatwg.org/#dom-document-createtreewalker>
    fn CreateTreeWalker(
        &self,
        cx: &mut JSContext,
        root: &Node,
        what_to_show: u32,
        filter: Option<RootedCallback<NodeFilter>>,
    ) -> DomRoot<TreeWalker> {
        TreeWalker::new(cx, self, root, what_to_show, filter)
    }

    /// <https://html.spec.whatwg.org/multipage/#document.title>
    fn Title(&self) -> DOMString {
        self.title().unwrap_or_default()
    }

    /// <https://html.spec.whatwg.org/multipage/#document.title>
    fn SetTitle(&self, cx: &mut JSContext, title: DOMString) {
        let root = match self.GetDocumentElement() {
            Some(root) => root,
            None => return,
        };

        // > On setting, the steps corresponding to the first matching condition in the following list must be run:
        // ↪ If the document element is an SVG svg element
        let node = if root.namespace() == &ns!(svg) && root.local_name() == &local_name!("svg") {
            // Step 1. If there is an SVG title element that is a child of the document element,
            // let element be the first such element.
            let elem = root
                .upcast::<Node>()
                .child_elements_unrooted(cx.no_gc())
                .find(|node| {
                    node.namespace() == &ns!(svg) && node.local_name() == &local_name!("title")
                });
            match elem {
                Some(elem) => UnrootedDom::upcast::<Node>(elem).as_rooted(),
                // Step 2. Otherwise:
                None => {
                    // Step 2.1 Let element be the result of creating an element given the document element's
                    // node document, "title", and the SVG namespace.
                    let name = QualName::new(None, ns!(svg), local_name!("title"));
                    let elem = Element::create(
                        cx,
                        name,
                        None,
                        self,
                        ElementCreator::ScriptCreated,
                        CustomElementCreationMode::Synchronous,
                        None,
                    );

                    // Step 2.2 Insert element as the first child of the document element.
                    let parent = root.upcast::<Node>();
                    let child = elem.upcast::<Node>();
                    parent
                        .InsertBefore(cx, child, parent.GetFirstChild().as_deref())
                        .unwrap()
                },
            }
        }
        // ↪ If the document element is in the HTML namespace
        else if root.namespace() == &ns!(html) {
            let elem = root
                .upcast::<Node>()
                .traverse_preorder_unrooted(cx.no_gc(), ShadowIncluding::No)
                .find(|node| node.is::<HTMLTitleElement>());
            match elem {
                // Step 2. If the title element is non-null, let element be the title element.
                Some(elem) => elem.as_rooted(),
                // Step 3. Otherwise:
                None => match self.GetHead() {
                    Some(head) => {
                        // Step 3.1 Let element be the result of creating an element given the
                        // document element's node document, "title", and the HTML namespace.
                        let name = QualName::new(None, ns!(html), local_name!("title"));
                        let elem = Element::create(
                            cx,
                            name,
                            None,
                            self,
                            ElementCreator::ScriptCreated,
                            CustomElementCreationMode::Synchronous,
                            None,
                        );

                        // Step 3.2 Append element to the head element.
                        head.upcast::<Node>()
                            .AppendChild(cx, elem.upcast())
                            .unwrap()
                    },
                    // Step 1. If the title element is null and the head element is null, then return.
                    None => return,
                },
            }
        }
        // ↪ Otherwise
        else {
            // Do nothing.
            return;
        };

        // Step 3. of "↪ If the document element is an SVG svg element"
        // Step 4. of "↪ If the document element is in the HTML namespace"
        //
        // > String replace all with the given value within element.
        node.set_text_content_for_element(cx, Some(title));
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-dir>
    fn Dir(&self) -> DOMString {
        self.get_html_element()
            .map(|html| html.upcast::<HTMLElement>().Dir())
            .unwrap_or_default()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-dir>
    fn SetDir(&self, cx: &mut JSContext, dir: DOMString) {
        if let Some(html) = self.get_html_element() {
            html.upcast::<HTMLElement>().SetDir(cx, dir);
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-head>
    fn GetHead(&self) -> Option<DomRoot<HTMLHeadElement>> {
        self.get_html_element()
            .and_then(|root| root.upcast::<Node>().children().find_map(DomRoot::downcast))
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-currentscript>
    fn GetCurrentScript(&self) -> Option<DomRoot<Element>> {
        self.current_script.get()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-body>
    fn GetBody(&self) -> Option<DomRoot<HTMLElement>> {
        // > The body element of a document is the first of the html element's children
        // > that is either a body element or a frameset element, or null if there is no such element.
        self.get_html_element().and_then(|root| {
            let node = root.upcast::<Node>();
            node.children()
                .find(|child| {
                    matches!(
                        child.type_id(),
                        NodeTypeId::Element(ElementTypeId::HTMLElement(
                            HTMLElementTypeId::HTMLBodyElement,
                        )) | NodeTypeId::Element(ElementTypeId::HTMLElement(
                            HTMLElementTypeId::HTMLFrameSetElement,
                        ))
                    )
                })
                .map(|node| DomRoot::downcast(node).unwrap())
        })
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-body>
    fn SetBody(&self, cx: &mut JSContext, new_body: Option<&HTMLElement>) -> ErrorResult {
        // Step 1. If the new value is not a body or frameset element, then throw a "HierarchyRequestError" DOMException.
        let new_body = match new_body {
            Some(new_body) => new_body,
            None => {
                return Err(Error::HierarchyRequest(Some(
                    "HTML element provided is neither a body nor a frameset element".into(),
                )));
            },
        };

        let node = new_body.upcast::<Node>();
        match node.type_id() {
            NodeTypeId::Element(ElementTypeId::HTMLElement(HTMLElementTypeId::HTMLBodyElement)) |
            NodeTypeId::Element(ElementTypeId::HTMLElement(
                HTMLElementTypeId::HTMLFrameSetElement,
            )) => {},
            _ => {
                return Err(Error::HierarchyRequest(Some(
                    "HTML element provided is neither a body nor a frameset element".into(),
                )));
            },
        }

        // Step 2. Otherwise, if the new value is the same as the body element, return.
        let old_body = self.GetBody();
        if old_body.as_deref() == Some(new_body) {
            return Ok(());
        }

        match (self.GetDocumentElement(), &old_body) {
            // Step 3. Otherwise, if the body element is not null,
            // then replace the body element with the new value within the body element's parent and return.
            (Some(ref root), Some(child)) => {
                let root = root.upcast::<Node>();
                root.ReplaceChild(cx, new_body.upcast(), child.upcast())
                    .map(|_| ())
            },

            // Step 4. Otherwise, if there is no document element, throw a "HierarchyRequestError" DOMException.
            (None, _) => Err(Error::HierarchyRequest(Some(
                "Document element is missing".into(),
            ))),

            // Step 5. Otherwise, the body element is null, but there's a document element.
            // Append the new value to the document element.
            (Some(ref root), &None) => {
                let root = root.upcast::<Node>();
                root.AppendChild(cx, new_body.upcast()).map(|_| ())
            },
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-getelementsbyname>
    fn GetElementsByName(&self, cx: &mut JSContext, name: DOMString) -> DomRoot<NodeList> {
        NodeList::new_elements_by_name_list(cx, self.window(), self, name)
    }

    /// Sanderling: <https://html.spec.whatwg.org/multipage/#dom-document-all>
    ///
    /// Servo has none. Pages that compare a value with `document.all`, as YouTube's do with
    /// everything they show, then took every undefined value for it.
    #[expect(unsafe_code)]
    fn All(&self, cx: &mut JSContext, mut retval: MutableHandleValue) {
        let all = self.all.or_init(|| {
            HTMLCollection::new_with_filter_fn(cx, &self.window, self.upcast(), |_, _| true)
        });
        rooted!(&in(cx) let mut value = UndefinedValue());
        all.to_jsval(cx, value.handle_mut());
        rooted!(&in(cx) let object = value.to_object());
        // SAFETY: the object is of the current realm.
        retval.set(unsafe { document_all_value(cx, object.handle()) });
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-images>
    fn Images(&self, cx: &mut JSContext) -> DomRoot<HTMLCollection> {
        self.images.or_init(|| {
            HTMLCollection::new_with_filter_fn(cx, &self.window, self.upcast(), |element, _| {
                element.is::<HTMLImageElement>()
            })
        })
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-embeds>
    fn Embeds(&self, cx: &mut JSContext) -> DomRoot<HTMLCollection> {
        self.embeds.or_init(|| {
            HTMLCollection::new_with_filter_fn(cx, &self.window, self.upcast(), |element, _| {
                element.is::<HTMLEmbedElement>()
            })
        })
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-plugins>
    fn Plugins(&self, cx: &mut JSContext) -> DomRoot<HTMLCollection> {
        self.Embeds(cx)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-links>
    fn Links(&self, cx: &mut JSContext) -> DomRoot<HTMLCollection> {
        self.links.or_init(|| {
            HTMLCollection::new_with_filter_fn(cx, &self.window, self.upcast(), |element, _| {
                (element.is::<HTMLAnchorElement>() || element.is::<HTMLAreaElement>()) &&
                    element.has_attribute(&local_name!("href"))
            })
        })
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-forms>
    fn Forms(&self, cx: &mut JSContext) -> DomRoot<HTMLCollection> {
        self.forms.or_init(|| {
            HTMLCollection::new_with_filter_fn(cx, &self.window, self.upcast(), |element, _| {
                element.is::<HTMLFormElement>()
            })
        })
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-scripts>
    fn Scripts(&self, cx: &mut JSContext) -> DomRoot<HTMLCollection> {
        self.scripts.or_init(|| {
            HTMLCollection::new_with_filter_fn(cx, &self.window, self.upcast(), |element, _| {
                element.is::<HTMLScriptElement>()
            })
        })
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-anchors>
    fn Anchors(&self, cx: &mut JSContext) -> DomRoot<HTMLCollection> {
        self.anchors.or_init(|| {
            HTMLCollection::new_with_filter_fn(cx, &self.window, self.upcast(), |element, _| {
                element.is::<HTMLAnchorElement>() && element.has_attribute(&local_name!("href"))
            })
        })
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-applets>
    fn Applets(&self, cx: &mut JSContext) -> DomRoot<HTMLCollection> {
        self.applets
            .or_init(|| HTMLCollection::always_empty(cx, &self.window, self.upcast()))
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-location>
    fn GetLocation(&self, cx: &mut JSContext) -> Option<DomRoot<Location>> {
        if self.is_fully_active() {
            Some(self.window.Location(cx))
        } else {
            None
        }
    }

    /// <https://dom.spec.whatwg.org/#dom-parentnode-children>
    fn Children(&self, cx: &mut JSContext) -> DomRoot<HTMLCollection> {
        // Sanderling: match `Element::Children` and `DocumentFragment::Children`.
        self.upcast::<Node>().children_collection(cx)
    }

    /// <https://dom.spec.whatwg.org/#dom-parentnode-firstelementchild>
    fn GetFirstElementChild(&self) -> Option<DomRoot<Element>> {
        self.upcast::<Node>().child_elements().next()
    }

    /// <https://dom.spec.whatwg.org/#dom-parentnode-lastelementchild>
    fn GetLastElementChild(&self) -> Option<DomRoot<Element>> {
        self.upcast::<Node>()
            .rev_children()
            .find_map(DomRoot::downcast)
    }

    /// <https://dom.spec.whatwg.org/#dom-parentnode-childelementcount>
    fn ChildElementCount(&self) -> u32 {
        self.upcast::<Node>().child_elements().count() as u32
    }

    /// <https://dom.spec.whatwg.org/#dom-parentnode-prepend>
    fn Prepend(&self, cx: &mut JSContext, nodes: Vec<NodeOrString>) -> ErrorResult {
        self.upcast::<Node>().prepend(cx, nodes)
    }

    /// <https://dom.spec.whatwg.org/#dom-parentnode-append>
    fn Append(&self, cx: &mut JSContext, nodes: Vec<NodeOrString>) -> ErrorResult {
        self.upcast::<Node>().append(cx, nodes)
    }

    /// <https://dom.spec.whatwg.org/#dom-parentnode-replacechildren>
    fn ReplaceChildren(&self, cx: &mut JSContext, nodes: Vec<NodeOrString>) -> ErrorResult {
        self.upcast::<Node>().replace_children(cx, nodes)
    }

    /// <https://dom.spec.whatwg.org/#dom-parentnode-movebefore>
    fn MoveBefore(&self, cx: &mut JSContext, node: &Node, child: Option<&Node>) -> ErrorResult {
        self.upcast::<Node>().move_before(cx, node, child)
    }

    /// <https://dom.spec.whatwg.org/#dom-parentnode-queryselector>
    fn QuerySelector(
        &self,
        cx: &mut JSContext,
        selectors: DOMString,
    ) -> Fallible<Option<DomRoot<Element>>> {
        self.upcast::<Node>().query_selector(cx.no_gc(), selectors)
    }

    /// <https://dom.spec.whatwg.org/#dom-parentnode-queryselectorall>
    fn QuerySelectorAll(
        &self,
        cx: &mut JSContext,
        selectors: DOMString,
    ) -> Fallible<DomRoot<NodeList>> {
        self.upcast::<Node>().query_selector_all(cx, selectors)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-readystate>
    fn ReadyState(&self) -> DocumentReadyState {
        self.ready_state.get()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-defaultview>
    fn GetDefaultView(&self) -> Option<DomRoot<Window>> {
        if self.has_browsing_context {
            Some(DomRoot::from_ref(&*self.window))
        } else {
            None
        }
    }

    /// <https://privacycg.github.io/storage-access/#dom-document-hasstorageaccess>
    fn HasStorageAccess(&self, cx: &mut JSContext) -> RootedPromise {
        // Frames from other sites always have their cookies here, so only documents that can have
        // none at all are without access.
        let has_access = self.origin().is_tuple() && !self.is_cookie_averse();
        Promise::new_resolved(cx, self.window.as_global_scope(), has_access)
    }

    /// <https://privacycg.github.io/storage-access/#dom-document-requeststorageaccess>
    fn RequestStorageAccess(&self, cx: &mut JSContext) -> RootedPromise {
        let promise = Promise::new(cx, self.window.as_global_scope());
        if self.origin().is_tuple() && !self.is_cookie_averse() {
            promise.resolve_native(cx, &());
        } else {
            promise.reject_error(cx, Error::NotAllowed(None));
        }
        promise
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-cookie>
    fn GetCookie(&self) -> Fallible<DOMString> {
        if self.is_cookie_averse() {
            return Ok(DOMString::new());
        }

        if !self.origin().is_tuple() {
            return Err(Error::Security(Some("Document's origin is opaque".into())));
        }

        let url = self.url();
        let webview_id = self.window.webview_id();
        let place = self.frame_place();
        if let Some(cookies) = known_cookies::get(webview_id, &url, &place) {
            return Ok(DOMString::from(cookies));
        }
        let (tx, rx) =
            profile_generic_channel::channel(self.global().time_profiler_chan().clone()).unwrap();
        let _ = self
            .window
            .as_global_scope()
            .resource_threads()
            .send(GetCookieStringForUrl(
                url.clone(),
                tx,
                NonHTTP,
                place.clone(),
                webview_id,
            ));
        let cookies = rx.recv().unwrap().unwrap_or_default();
        known_cookies::keep(webview_id, url, place, cookies.clone());
        Ok(DOMString::from(cookies))
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-cookie>
    fn SetCookie(&self, cookie: DOMString) -> ErrorResult {
        if self.is_cookie_averse() {
            return Ok(());
        }

        if !self.origin().is_tuple() {
            return Err(Error::Security(Some("Document's origin is opaque".into())));
        }

        if !cookie.is_valid_for_cookie() {
            return Ok(());
        }

        // Changed for Sanderling: reads what other browsers do. On the way to the network code
        // `Secure` would be added where it is needed, and a name is needed.
        let cookies = parse_cookie(&cookie.to_string())
            .filter(|cookie| {
                let needs_secure = cookie.partitioned().unwrap_or(false) ||
                    cookie.same_site() == Some(SameSite::None);
                !cookie.name().is_empty() && (cookie.secure().unwrap_or(false) || !needs_secure)
            })
            .map(Serde)
            .into_iter()
            .collect();

        known_cookies::forget();
        let _ = self
            .window
            .as_global_scope()
            .resource_threads()
            .send(SetCookiesForUrl(
                self.url(),
                cookies,
                NonHTTP,
                self.frame_place(),
                Some(self.window.webview_id()),
            ));
        Ok(())
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-bgcolor>
    fn BgColor(&self) -> DOMString {
        self.get_body_attribute(&local_name!("bgcolor"))
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-bgcolor>
    fn SetBgColor(&self, cx: &mut JSContext, value: DOMString) {
        self.set_body_attribute(cx, &local_name!("bgcolor"), value)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-fgcolor>
    fn FgColor(&self) -> DOMString {
        self.get_body_attribute(&local_name!("text"))
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-fgcolor>
    fn SetFgColor(&self, cx: &mut JSContext, value: DOMString) {
        self.set_body_attribute(cx, &local_name!("text"), value)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-linkcolor>
    fn LinkColor(&self) -> DOMString {
        self.get_body_attribute(&local_name!("link"))
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-linkcolor>
    fn SetLinkColor(&self, cx: &mut JSContext, value: DOMString) {
        self.set_body_attribute(cx, &local_name!("link"), value)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-vlinkcolor>
    fn VlinkColor(&self) -> DOMString {
        self.get_body_attribute(&local_name!("vlink"))
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-vlinkcolor>
    fn SetVlinkColor(&self, cx: &mut JSContext, value: DOMString) {
        self.set_body_attribute(cx, &local_name!("vlink"), value)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-alinkcolor>
    fn AlinkColor(&self) -> DOMString {
        self.get_body_attribute(&local_name!("alink"))
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-alinkcolor>
    fn SetAlinkColor(&self, cx: &mut JSContext, value: DOMString) {
        self.set_body_attribute(cx, &local_name!("alink"), value)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-tree-accessors:dom-document-nameditem-filter>
    fn NamedGetter(&self, cx: &mut JSContext, name: DOMString) -> Option<NamedPropertyValue> {
        if name.is_empty() {
            return None;
        }
        let name = Atom::from(name);

        // Step 1. Let elements be the list of named elements with the name name that are in a document tree
        // with the Document as their root.
        let elements_with_name = self.get_elements_with_name(cx, &name);
        let name_iter = elements_with_name
            .iter()
            .filter(|elem| is_named_element_with_name_attribute(elem));
        let elements_with_id = self.id_map.get_all(cx.no_gc(), self.upcast(), &name);
        let id_iter = elements_with_id
            .iter()
            .filter(|elem| is_named_element_with_id_attribute(elem));
        let mut elements = name_iter.chain(id_iter);

        // Step 2. If elements has only one element, and that element is an iframe element,
        // and that iframe element's content navigable is not null, then return the active
        // WindowProxy of the element's content navigable.

        // NOTE: We have to check if all remaining elements are equal to the first, since
        // the same element may appear in both lists.
        let first = elements.next()?;
        if elements.all(|other| first == other) {
            if let Some(nested_window_proxy) = first
                .downcast::<HTMLIFrameElement>()
                .and_then(|iframe| iframe.GetContentWindow())
            {
                return Some(NamedPropertyValue::WindowProxy(nested_window_proxy));
            }

            // Step 3. Otherwise, if elements has only one element, return that element.
            return Some(NamedPropertyValue::Element(DomRoot::from_ref(first)));
        }

        // Step 4. Otherwise, return an HTMLCollection rooted at the Document node,
        // whose filter matches only named elements with the name name.
        #[derive(JSTraceable, MallocSizeOf)]
        struct DocumentNamedGetter {
            #[no_trace]
            name: Atom,
        }
        impl CollectionFilter for DocumentNamedGetter {
            fn filter(&self, elem: &Element, _root: &Node) -> bool {
                let type_ = match elem.upcast::<Node>().type_id() {
                    NodeTypeId::Element(ElementTypeId::HTMLElement(type_)) => type_,
                    _ => return false,
                };
                match type_ {
                    HTMLElementTypeId::HTMLFormElement | HTMLElementTypeId::HTMLIFrameElement => {
                        elem.get_name().as_ref() == Some(&self.name)
                    },
                    HTMLElementTypeId::HTMLImageElement => elem.get_name().is_some_and(|name| {
                        name == *self.name ||
                            !name.is_empty() && elem.get_id().as_ref() == Some(&self.name)
                    }),
                    // Sanderling: <embed> and <object>, wherever they are.
                    HTMLElementTypeId::HTMLEmbedElement => {
                        elem.get_name().as_ref() == Some(&self.name)
                    },
                    HTMLElementTypeId::HTMLObjectElement => {
                        elem.get_name().as_ref() == Some(&self.name) ||
                            elem.get_id().as_ref() == Some(&self.name)
                    },
                    _ => false,
                }
            }
        }
        let collection = HTMLCollection::create(
            cx,
            self.window(),
            self.upcast(),
            Box::new(DocumentNamedGetter { name }),
        );
        Some(NamedPropertyValue::HTMLCollection(collection))
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-tree-accessors:supported-property-names>
    fn SupportedPropertyNames(&self, no_gc: &NoGC) -> Vec<DOMString> {
        let mut names_with_first_named_element_map = HashMap::new();
        self.name_map
            .for_each(no_gc, self.upcast(), |name, elements| {
                if name.is_empty() {
                    return;
                }
                let mut name_iter = elements
                    .iter()
                    .filter(|elem| is_named_element_with_name_attribute(elem));
                if let Some(first) = name_iter.next() {
                    names_with_first_named_element_map.insert(name.clone(), first.as_rooted());
                }
            });

        self.id_map.for_each(no_gc, self.upcast(), |id, elements| {
            if id.is_empty() {
                return;
            }
            let mut id_iter = elements
                .iter()
                .filter(|elem| is_named_element_with_id_attribute(elem));
            if let Some(first) = id_iter.next() {
                match names_with_first_named_element_map.entry(id.clone()) {
                    Vacant(entry) => drop(entry.insert(first.as_rooted())),
                    Occupied(mut entry) => {
                        if first
                            .upcast::<Node>()
                            .is_before(no_gc, entry.get().upcast())
                        {
                            *entry.get_mut() = first.as_rooted();
                        }
                    },
                }
            }
        });

        let mut names_with_first_named_element_vec: Vec<_> =
            names_with_first_named_element_map.into_iter().collect();
        names_with_first_named_element_vec.sort_unstable_by(|a, b| {
            if a.1 == b.1 {
                // This can happen if an img has an id different from its name,
                // spec does not say which string to put first.
                a.0.cmp(&b.0)
            } else if a.1.upcast::<Node>().is_before(no_gc, b.1.upcast::<Node>()) {
                Ordering::Less
            } else {
                Ordering::Greater
            }
        });

        names_with_first_named_element_vec
            .into_iter()
            .map(|(k, _)| TracedDOMString::from(k).root())
            .collect()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-clear>
    fn Clear(&self) {
        // This method intentionally does nothing
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-captureevents>
    fn CaptureEvents(&self) {
        // This method intentionally does nothing
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-releaseevents>
    fn ReleaseEvents(&self) {
        // This method intentionally does nothing
    }

    /// <https://drafts.csswg.org/cssom-view/#dom-document-elementfrompoint>
    fn ElementFromPoint(
        &self,
        cx: &mut JSContext,
        x: Finite<f64>,
        y: Finite<f64>,
    ) -> Option<DomRoot<Element>> {
        self.document_or_shadow_root.element_from_point(
            cx,
            self.upcast(),
            x,
            y,
            self.GetDocumentElement(),
            self.has_browsing_context,
        )
    }

    /// <https://drafts.csswg.org/cssom-view/#dom-document-caretpositionfrompoint>
    fn CaretPositionFromPoint(
        &self,
        cx: &mut JSContext,
        x: Finite<f64>,
        y: Finite<f64>,
        options: &CaretPositionFromPointOptions,
    ) -> Option<DomRoot<CaretPosition>> {
        let place =
            self.caret_from_point(cx, euclid::default::Point2D::new(*x as f32, *y as f32))?;
        let (mut node, mut offset) = (place.container, place.offset);
        // What is inside a shadow tree that the page doesn't name counts as its host.
        while let Some(shadow_root) = node.containing_shadow_root() {
            if options.shadowRoots.iter().any(|root| **root == *shadow_root) {
                break;
            }
            let host = DomRoot::upcast::<Node>(shadow_root.upcast::<DocumentFragment>().host()?);
            offset = host.index();
            node = host.GetParentNode()?;
        }
        Some(CaretPosition::new(cx, &node, offset))
    }

    /// Sanderling: This is not in any standard, but Chromium, Safari and Firefox have it.
    fn CaretRangeFromPoint(
        &self,
        cx: &mut JSContext,
        x: Finite<f64>,
        y: Finite<f64>,
    ) -> Option<DomRoot<Range>> {
        let place =
            self.caret_from_point(cx, euclid::default::Point2D::new(*x as f32, *y as f32))?;
        let (node, offset) = (&place.container, place.offset);
        Some(Range::new(cx, self, node, offset, node, offset))
    }

    /// <https://drafts.csswg.org/cssom-view/#dom-document-elementsfrompoint>
    fn ElementsFromPoint(
        &self,
        cx: &mut JSContext,
        x: Finite<f64>,
        y: Finite<f64>,
    ) -> Vec<DomRoot<Element>> {
        self.document_or_shadow_root.elements_from_point(
            cx,
            self.upcast(),
            x,
            y,
            self.GetDocumentElement(),
            self.has_browsing_context,
        )
    }

    /// <https://drafts.csswg.org/cssom-view/#dom-document-scrollingelement>
    fn GetScrollingElement(&self, cx: &mut JSContext) -> Option<DomRoot<Element>> {
        // Step 1. If the Document is in quirks mode, follow these steps:
        if self.quirks_mode() == QuirksMode::Quirks {
            // Step 1.1. If the body element exists,
            if let Some(ref body) = self.GetBody() {
                let e = body.upcast::<Element>();
                // and it is not potentially scrollable, return the body element and abort these steps.
                // For this purpose, a value of overflow:clip on the body element’s parent element
                // must be treated as overflow:hidden.
                if !e.is_potentially_scrollable_body_for_scrolling_element(cx) {
                    return Some(DomRoot::from_ref(e));
                }
            }

            // Step 1.2. Return null and abort these steps.
            return None;
        }

        // Step 2. If there is a root element, return the root element and abort these steps.
        // Step 3. Return null.
        self.GetDocumentElement()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-open>
    fn Open(
        &self,
        cx: &mut JSContext,
        _unused1: Option<DOMString>,
        _unused2: Option<DOMString>,
    ) -> Fallible<DomRoot<Document>> {
        // Step 1. If document is an XML document, then throw an "InvalidStateError" DOMException.
        if !self.is_html_document() {
            return Err(Error::InvalidState(Some(
                "Document must be a HTML document".into(),
            )));
        }

        // Step 2. If document's throw-on-dynamic-markup-insertion counter is greater than 0,
        // then throw an "InvalidStateError" DOMException.
        if self.throw_on_dynamic_markup_insertion_counter.get() > 0 {
            return Err(Error::InvalidState(Some(
                "A custom element constructor attempted to open, close or write to this document"
                    .into(),
            )));
        }

        // Step 3. Let entryDocument be the entry global object's associated Document.
        let entry_responsible_document = GlobalScope::entry().as_window().Document();

        // Step 4. If document's origin is not same origin to entryDocument's origin,
        // then throw a "SecurityError" DOMException.
        if !self
            .origin()
            .same_origin(&entry_responsible_document.origin())
        {
            return Err(Error::Security(Some(
                "Document's origin is not the same as entry global's document origin".into(),
            )));
        }

        // Step 5. If document has an active parser whose script nesting level is greater than 0,
        // then return document.
        if self
            .active_parser()
            .is_some_and(|parser| parser.script_nesting_level() > 0)
        {
            return Ok(DomRoot::from_ref(self));
        }

        // Step 6. Similarly, if document's unload counter is greater than 0, then return document.
        if self.is_prompting_or_unloading() {
            return Ok(DomRoot::from_ref(self));
        }

        // Step 7. If document's active parser was aborted is true, then return document.
        if self.active_parser_was_aborted.get() {
            return Ok(DomRoot::from_ref(self));
        }

        // TODO: prompt to unload.
        // TODO: set unload_event_start and unload_event_end

        self.window().set_navigation_start();

        // Step 8. If document's node navigable is non-null and document's node navigable's
        // ongoing navigation is a navigation ID, then stop loading document's node navigable.
        // TODO: https://github.com/servo/servo/issues/21937
        if self.has_browsing_context() {
            // spec says "stop document loading",
            // which is a process that does more than just abort
            self.abort(cx, AbortReason::DocumentOpen);
        }

        // Step 9. For each shadow-including inclusive descendant node of document,
        // erase all event listeners and handlers given node.
        for node in self
            .upcast::<Node>()
            .traverse_preorder_unrooted(cx.no_gc(), ShadowIncluding::Yes)
        {
            node.upcast::<EventTarget>().remove_all_listeners(cx);
        }

        // Step 10. If document is the associated Document of document's relevant global object,
        // then erase all event listeners and handlers given document's relevant global object.
        if self.window.Document() == DomRoot::from_ref(self) {
            self.window.upcast::<EventTarget>().remove_all_listeners(cx);
            // Sanderling: it follows how far the page is.
            self.window.call_inspector(cx, c"inspectorReopened", &[]);
        }

        // Step 11. Replace all with null within document.
        Node::replace_all(cx, None, self.upcast::<Node>());

        // Specs and tests are in a state of flux about whether
        // we want to clear the selection when we remove the contents;
        // WPT selection/Document-open.html wants us to not clear it
        // as of Feb 1 2020

        // Step 12. If document is fully active, then:
        if self.is_fully_active() {
            // Step 12.1. Let newURL be a copy of entryDocument's URL.
            let mut new_url = entry_responsible_document.url();

            // Step 12.2. If entryDocument is not document, then set newURL's fragment to null.
            if entry_responsible_document != DomRoot::from_ref(self) {
                new_url.set_fragment(None);
            }

            // Step 12.3. Run the URL and history update steps with document and newURL.
            // TODO: https://github.com/servo/servo/issues/21939
            self.set_url(new_url);
        }

        // Step 13. Set document's is initial about:blank to false.
        self.is_initial_about_blank.set(false);

        // Step 14. If document's iframe load in progress flag is set, then set document's mute
        // iframe load flag.
        if self.iframe_load_in_progress.get() {
            self.mute_iframe_load.set(true);
        }

        // Step 15: Set document to no-quirks mode.
        self.set_quirks_mode(QuirksMode::NoQuirks);

        // Step 16. Create a new HTML parser and associate it with document. This is a
        // script-created parser (meaning that it can be closed by the document.open() and
        // document.close() methods, and that the tokenizer will wait for an explicit call to
        // document.close() before emitting an end-of-file token). The encoding confidence is
        // irrelevant.
        let resource_threads = self.window.as_global_scope().resource_threads().clone();
        *self.loader.borrow_mut() =
            DocumentLoader::new_with_threads(resource_threads, Some(self.url()));
        ServoParser::parse_html_script_input(cx, self, self.url());

        // Step 17. Set the insertion point to point at just before the end of the input stream
        // (which at this point will be empty).
        // Handled when creating the parser in step 16

        // Step 18. Update the current document readiness of document to "loading".
        self.update_the_current_document_readiness(cx, DocumentReadyState::Loading);

        // Step 19. Return document.
        Ok(DomRoot::from_ref(self))
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-open-window>
    fn Open_(
        &self,
        cx: &mut JSContext,
        url: USVString,
        target: DOMString,
        features: DOMString,
    ) -> Fallible<Option<DomRoot<WindowProxy>>> {
        if self.is_fully_active() {
            self.browsing_context()
                .ok_or(Error::InvalidAccess(Some(
                    "Failed to get browsing context".into(),
                )))?
                .open(cx, url, target, features)
        } else {
            Err(Error::InvalidAccess(Some(
                "Document is not fully active".into(),
            )))
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-write>
    fn Write(&self, cx: &mut JSContext, text: Vec<TrustedHTMLOrString>) -> ErrorResult {
        // The document.write(...text) method steps are to run the document write steps
        // with this, text, false, and "Document write".
        self.write(cx, text, false, "Document", "write")
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-writeln>
    fn Writeln(&self, cx: &mut JSContext, text: Vec<TrustedHTMLOrString>) -> ErrorResult {
        // The document.writeln(...text) method steps are to run the document write steps
        // with this, text, true, and "Document writeln".
        self.write(cx, text, true, "Document", "writeln")
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-close>
    fn Close(&self, cx: &mut JSContext) -> ErrorResult {
        if !self.is_html_document() {
            // Step 1. If this is an XML document, then throw an "InvalidStateError" DOMException.
            return Err(Error::InvalidState(Some(
                "Document must be a HTML document".into(),
            )));
        }

        // Step 2. If this's throw-on-dynamic-markup-insertion counter is greater than zero,
        // then throw an "InvalidStateError" DOMException.
        if self.throw_on_dynamic_markup_insertion_counter.get() > 0 {
            return Err(Error::InvalidState(Some(
                "A custom element constructor attempted to open, close or write to this document"
                    .into(),
            )));
        }

        // Step 3. If there is no script-created parser associated with this, then return.
        let parser = match self.get_current_parser() {
            Some(ref parser) if parser.is_script_created() => DomRoot::from_ref(&**parser),
            _ => {
                return Ok(());
            },
        };

        // parser.close implements the remainder of this algorithm
        parser.close(cx);

        Ok(())
    }

    /// <https://w3c.github.io/editing/docs/execCommand/#execcommand()>
    fn ExecCommand(
        &self,
        cx: &mut JSContext,
        command_id: DOMString,
        _show_ui: bool,
        value: TrustedHTMLOrString,
    ) -> Fallible<bool> {
        let value = if command_id.str().eq_ignore_ascii_case("insertHTML") {
            TrustedHTML::get_trusted_type_compliant_string(
                cx,
                self.window.as_global_scope(),
                value,
                "Document execCommand",
            )?
        } else {
            match value {
                TrustedHTMLOrString::TrustedHTML(trusted_html) => {
                    trusted_html.data().clone().root()
                },
                TrustedHTMLOrString::String(value) => value,
            }
        };

        Ok(self.exec_command_for_command_id(cx, command_id, value))
    }

    /// <https://w3c.github.io/editing/docs/execCommand/#querycommandenabled()>
    fn QueryCommandEnabled(&self, cx: &mut JSContext, command_id: DOMString) -> bool {
        // Step 2. Return true if command is both supported and enabled, false otherwise.
        self.check_support_and_enabled(cx, &command_id).is_some()
    }

    /// <https://w3c.github.io/editing/docs/execCommand/#querycommandsupported()>
    fn QueryCommandSupported(&self, command_id: DOMString) -> bool {
        // > When the queryCommandSupported(command) method on the Document interface is invoked,
        // the user agent must return true if command is supported and available
        // within the current script on the current site, and false otherwise.
        self.is_command_supported(command_id)
    }

    /// <https://w3c.github.io/editing/docs/execCommand/#querycommandindeterm()>
    fn QueryCommandIndeterm(&self, cx: &mut JSContext, command_id: DOMString) -> bool {
        self.is_command_indeterminate(cx, command_id)
    }

    /// <https://w3c.github.io/editing/docs/execCommand/#querycommandstate()>
    fn QueryCommandState(&self, cx: &mut JSContext, command_id: DOMString) -> bool {
        self.command_state_for_command(cx, command_id)
    }

    /// <https://w3c.github.io/editing/docs/execCommand/#querycommandvalue()>
    fn QueryCommandValue(&self, cx: &mut JSContext, command_id: DOMString) -> DOMString {
        self.command_value_for_command(cx, command_id)
    }

    /// <https://w3c.github.io/picture-in-picture/#dom-document-pictureinpictureenabled>
    fn PictureInPictureEnabled(&self) -> bool {
        true
    }

    /// <https://w3c.github.io/picture-in-picture/#dom-documentorshadowroot-pictureinpictureelement>
    fn GetPictureInPictureElement(&self) -> Option<DomRoot<Element>> {
        // The element is found in the same way as that which fills the screen.
        DocumentOrShadowRoot::get_fullscreen_element(
            &self.node,
            self.small_window_video().map(DomRoot::upcast),
        )
    }

    /// <https://w3c.github.io/picture-in-picture/#dom-document-exitpictureinpicture>
    fn ExitPictureInPicture(&self, cx: &mut CurrentRealm) -> RootedPromise {
        let promise = Promise::new_in_realm(cx);
        match self.small_window_video() {
            Some(video) => video.leave_small_window(Some(&promise)),
            None => promise.reject_error(
                cx,
                Error::InvalidState(Some("No video is in a small window".into())),
            ),
        }
        promise
    }

    /// <https://fullscreen.spec.whatwg.org/#dom-document-fullscreenenabled>
    fn FullscreenEnabled(&self) -> bool {
        // > The fullscreenEnabled getter steps are to return true if this is allowed to use the
        // > "fullscreen" feature and fullscreen is supported, and false otherwise.
        self.overlay_handler().is_allowed_to_use_fullscreen() &&
            self.overlay_handler().fullscreen_is_supported()
    }

    /// <https://fullscreen.spec.whatwg.org/#dom-document-fullscreen>
    fn Fullscreen(&self) -> bool {
        // > The fullscreen getter steps are to return false if this’s fullscreen element is null,
        // > and true otherwise.
        self.overlay_handler().fullscreen_element().is_some()
    }

    /// <https://fullscreen.spec.whatwg.org/#dom-document-fullscreenelement>
    fn GetFullscreenElement(&self) -> Option<DomRoot<Element>> {
        DocumentOrShadowRoot::get_fullscreen_element(
            &self.node,
            self.overlay_handler().fullscreen_element(),
        )
    }

    /// <https://fullscreen.spec.whatwg.org/#dom-document-exitfullscreen>
    fn ExitFullscreen(&self, cx: &mut CurrentRealm) -> RootedPromise {
        // > The exitFullscreen() method steps are to return the result of running exit fullscreen
        // > on this.
        self.overlay_handler().exit_fullscreen(cx)
    }

    // check-tidy: no specs after this line
    // Servo only API to get an instance of the controls of a specific
    // media element matching the given id.
    fn ServoGetMediaControls(&self, id: DOMString) -> Fallible<DomRoot<ShadowRoot>> {
        match self.media_controls.borrow().get(&*id.str()) {
            Some(m) => Ok(DomRoot::from_ref(m)),
            None => Err(Error::InvalidAccess(Some(
                "No registered media controls exist with provided id".into(),
            ))),
        }
    }

    /// <https://w3c.github.io/selection-api/#dom-document-getselection>
    fn GetSelection(&self, cx: &mut JSContext) -> Option<DomRoot<Selection>> {
        if self.has_browsing_context {
            Some(self.selection.or_init(|| Selection::new(cx, self)))
        } else {
            None
        }
    }

    /// <https://drafts.csswg.org/css-font-loading/#font-face-source>
    fn Fonts(&self, cx: &mut JSContext) -> DomRoot<FontFaceSet> {
        self.fonts
            .or_init(|| FontFaceSet::new(cx, &self.global(), None))
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-hidden>
    fn Hidden(&self) -> bool {
        self.visibility_state.get() == DocumentVisibilityState::Hidden
    }

    /// <https://wicg.github.io/nav-speculation/prerendering.html#dom-document-prerendering>
    fn Prerendering(&self) -> bool {
        self.window.webview_state().is_prepared.get()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-document-visibilitystate>
    fn VisibilityState(&self) -> DocumentVisibilityState {
        self.visibility_state.get()
    }

    fn CreateExpression(
        &self,
        cx: &mut JSContext,
        expression: DOMString,
        resolver: Option<RootedCallback<XPathNSResolver>>,
    ) -> Fallible<DomRoot<crate::dom::types::XPathExpression>> {
        let parsed_expression =
            parse_expression(cx, &expression.str(), resolver, self.is_html_document())?;
        Ok(XPathExpression::new(
            cx,
            &self.window,
            None,
            parsed_expression,
        ))
    }

    fn CreateNSResolver(&self, cx: &mut JSContext, node_resolver: &Node) -> DomRoot<Node> {
        let global = self.global();
        let window = global.as_window();
        let evaluator = XPathEvaluator::new(cx, window, None);
        XPathEvaluatorMethods::<crate::DomTypeHolder>::CreateNSResolver(&*evaluator, node_resolver)
    }

    fn Evaluate(
        &self,
        cx: &mut JSContext,
        expression: DOMString,
        context_node: &Node,
        resolver: Option<RootedCallback<XPathNSResolver>>,
        result_type: u16,
        result: Option<&crate::dom::types::XPathResult>,
    ) -> Fallible<DomRoot<crate::dom::types::XPathResult>> {
        let parsed_expression =
            parse_expression(cx, &expression.str(), resolver, self.is_html_document())?;
        XPathExpression::new(cx, &self.window, None, parsed_expression).evaluate_internal(
            cx,
            context_node,
            result_type,
            result,
        )
    }

    /// <https://drafts.csswg.org/cssom/#dom-documentorshadowroot-adoptedstylesheets>
    ///
    /// To react to an ObservableArray indexed write:
    /// 1. Convert the binding-provided context into a JS API context.
    /// 2. Insert `value` at `index` in the DOM-side list.
    /// 3. Reconcile the effective constructed stylesheets for this document.
    fn OnSetAdoptedStyleSheets(
        &self,
        cx: &mut JSContext,
        value: DomRoot<CSSStyleSheet>,
        index: u32,
    ) -> ErrorResult {
        let world = self.window.world_number(cx);
        DocumentOrShadowRoot::on_set_adopted_stylesheets(
            self.adopted_stylesheets.safe_borrow_mut(cx).as_mut(),
            &mut self.stylesheet_adopters.borrow_mut(),
            world,
            &value,
            index,
            &StyleSheetListOwner::Document(Dom::from_ref(self)),
        )
    }

    /// <https://drafts.csswg.org/cssom/#dom-documentorshadowroot-adoptedstylesheets>
    ///
    /// To react to an ObservableArray deletion:
    /// 1. Convert the binding-provided context into a JS API context.
    /// 2. Remove the entry at `index` from the DOM-side list.
    /// 3. Reconcile the effective constructed stylesheets for this document.
    fn OnDeleteAdoptedStyleSheets(
        &self,
        cx: &mut JSContext,
        _value: DomRoot<CSSStyleSheet>,
        index: u32,
    ) -> ErrorResult {
        let world = self.window.world_number(cx);
        DocumentOrShadowRoot::on_delete_adopted_stylesheets(
            self.adopted_stylesheets.safe_borrow_mut(cx).as_mut(),
            &mut self.stylesheet_adopters.borrow_mut(),
            world,
            index,
            &StyleSheetListOwner::Document(Dom::from_ref(self)),
        )
    }

    fn Timeline(&self) -> DomRoot<DocumentTimeline> {
        self.timeline.as_rooted()
    }
}

fn update_with_current_instant(marker: &Cell<Option<CrossProcessInstant>>) {
    if marker.get().is_none() {
        marker.set(Some(CrossProcessInstant::now()))
    }
}

#[derive(JSTraceable, MallocSizeOf)]
pub(crate) enum AnimationFrameCallback {
    #[cfg(feature = "devtools")]
    DevtoolsFramerateTick { actor_name: String },
    FrameRequestCallback {
        callback: TracedCallback<FrameRequestCallback>,
    },
    /// Of a video that has shown another picture.
    VideoFrame { video: Dom<HTMLVideoElement> },
}

impl js::gc::Rootable for AnimationFrameCallback {}

impl AnimationFrameCallback {
    fn call(&self, cx: &mut JSContext, document: &Document, now: f64) {
        match *self {
            #[cfg(feature = "devtools")]
            AnimationFrameCallback::DevtoolsFramerateTick { ref actor_name } => {
                let msg = ScriptToDevtoolsControlMsg::FramerateTick(actor_name.clone(), now);
                let devtools_sender = document.window().as_global_scope().devtools_chan().unwrap();
                devtools_sender.send(msg).unwrap();
            },
            AnimationFrameCallback::FrameRequestCallback { ref callback } => {
                // TODO(jdm): The spec says that any exceptions should be suppressed:
                // https://github.com/servo/servo/issues/6928
                let _ = callback.Call__(cx, Finite::wrap(now), ExceptionHandling::Report);
            },
            AnimationFrameCallback::VideoFrame { ref video } => {
                let video = DomRoot::from_ref(&**video);
                video.run_frame_callbacks(cx, now);
            },
        }
    }
}

#[derive(Default, JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct PendingInOrderScriptVec {
    scripts: DomRefCell<VecDeque<PendingScript>>,
}

impl PendingInOrderScriptVec {
    pub(crate) fn is_empty(&self) -> bool {
        self.scripts.borrow().is_empty()
    }

    pub(crate) fn push(&self, element: &HTMLScriptElement) {
        self.scripts
            .borrow_mut()
            .push_back(PendingScript::new(element));
    }

    fn loaded(&self, element: &HTMLScriptElement, result: ScriptResult) {
        let mut scripts = self.scripts.borrow_mut();
        let entry = scripts
            .iter_mut()
            .find(|entry| &*entry.element == element)
            .unwrap();
        entry.loaded(result);
    }

    /// Sanderling: for a list that can have been emptied since.
    pub(crate) fn loaded_if_there(&self, element: &HTMLScriptElement, result: ScriptResult) {
        let mut scripts = self.scripts.borrow_mut();
        if let Some(entry) = scripts.iter_mut().find(|entry| &*entry.element == element) {
            entry.loaded(result);
        }
    }

    pub(crate) fn take_all(&self) -> Vec<DomRoot<HTMLScriptElement>> {
        let scripts = self.scripts.take();
        scripts
            .iter()
            .map(|script| script.element.as_rooted())
            .collect()
    }

    pub(crate) fn take_next_ready_to_be_executed(
        &self,
    ) -> Option<(DomRoot<HTMLScriptElement>, ScriptResult)> {
        let mut scripts = self.scripts.borrow_mut();
        let pair = scripts.front_mut()?.take_result()?;
        scripts.pop_front();
        Some(pair)
    }

    fn clear(&self) {
        *self.scripts.borrow_mut() = Default::default();
    }
}

#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
struct PendingScript {
    element: Dom<HTMLScriptElement>,
    load: Option<TracedScriptResult>,
}

impl PendingScript {
    fn new(element: &HTMLScriptElement) -> Self {
        Self {
            element: Dom::from_ref(element),
            load: None,
        }
    }

    fn new_with_load(element: &HTMLScriptElement, load: Option<ScriptResult>) -> Self {
        Self {
            element: Dom::from_ref(element),
            load: load.map(|result| result.map(Into::into)),
        }
    }

    fn loaded(&mut self, result: ScriptResult) {
        assert!(self.load.is_none());
        self.load = Some(result.map(Into::into));
    }

    fn take_result(&mut self) -> Option<(DomRoot<HTMLScriptElement>, ScriptResult)> {
        self.load
            .take()
            .map(|result| (DomRoot::from_ref(&*self.element), result.map(Into::into)))
    }
}

fn is_named_element_with_name_attribute(elem: &Element) -> bool {
    let type_ = match elem.upcast::<Node>().type_id() {
        NodeTypeId::Element(ElementTypeId::HTMLElement(type_)) => type_,
        _ => return false,
    };
    match type_ {
        // Sanderling: also <embed> and <object>, wherever they are.
        HTMLElementTypeId::HTMLEmbedElement |
        HTMLElementTypeId::HTMLFormElement |
        HTMLElementTypeId::HTMLIFrameElement |
        HTMLElementTypeId::HTMLImageElement |
        HTMLElementTypeId::HTMLObjectElement => true,
        _ => false,
    }
}

fn is_named_element_with_id_attribute(elem: &Element) -> bool {
    elem.is::<HTMLObjectElement>() ||
        elem.is::<HTMLImageElement>() && elem.get_name().is_some_and(|name| !name.is_empty())
}

impl DocumentHelpers for Document {
    fn ensure_safe_to_run_script_or_layout(&self) {
        Document::ensure_safe_to_run_script_or_layout(self)
    }
}

/// Iterator for ancestor navigables whose active document is in this script thread, returning the
/// active documents of the navigables. Stops at the first ancestor whose document is not local.
/// <https://html.spec.whatwg.org/multipage/#ancestor-navigables>
// TODO: Find a way for something equivalent for documents in other script threads.
pub(crate) struct LocalAncestorNavigablesIterator {
    document: DomRoot<Document>,
}

impl LocalAncestorNavigablesIterator {
    pub(crate) fn new(document: DomRoot<Document>) -> Self {
        Self { document }
    }
}

impl Iterator for LocalAncestorNavigablesIterator {
    type Item = DomRoot<Document>;

    fn next(&mut self) -> Option<Self::Item> {
        let window_proxy = self.document.browsing_context()?;
        self.document = window_proxy.parent()?.document()?;
        Some(self.document.clone())
    }
}

/// Iterator for descendant navigables whose active document is in this script thread, in a
/// shadow-including tree order, returning the active documents of the navigables.
/// This does not descend into navigables whose document is not local.
/// <https://html.spec.whatwg.org/multipage/#descendant-navigables>
// TODO: Find a way for something equivalent for documents in other script threads.
pub(crate) struct LocalDescendantNavigablesIterator {
    stack: Vec<Box<dyn Iterator<Item = DomRoot<HTMLIFrameElement>>>>,
}

impl LocalDescendantNavigablesIterator {
    pub(crate) fn new(document: &Document) -> Self {
        let iframes: Vec<DomRoot<HTMLIFrameElement>> = document.iframes().iter().collect();
        Self {
            stack: vec![Box::new(iframes.into_iter())],
        }
    }

    fn get_next_iframe(&mut self) -> Option<DomRoot<HTMLIFrameElement>> {
        let mut cur_iframe = self.stack.last_mut()?.next();
        while cur_iframe.is_none() {
            self.stack.pop();
            cur_iframe = self.stack.last_mut()?.next();
        }
        cur_iframe
    }
}

impl Iterator for LocalDescendantNavigablesIterator {
    type Item = DomRoot<Document>;

    fn next(&mut self) -> Option<Self::Item> {
        while let Some(iframe) = self.get_next_iframe() {
            let Some(pipeline_id) = iframe.pipeline_id() else {
                continue;
            };

            if let Some(document) = ScriptThread::find_document(pipeline_id) {
                let child_iframes: Vec<DomRoot<HTMLIFrameElement>> =
                    document.iframes().iter().collect();
                self.stack.push(Box::new(child_iframes.into_iter()));
                return Some(document);
            } else {
                continue;
            };
        }
        None
    }
}
