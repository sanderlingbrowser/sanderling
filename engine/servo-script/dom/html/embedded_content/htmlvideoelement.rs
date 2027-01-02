/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use atomic_refcell::AtomicRefCell;
use bytes::Bytes;
use dom_struct::dom_struct;
use euclid::default::Size2D;
use html5ever::{LocalName, Prefix, local_name, ns};
use js::context::{JSContext, NoGC};
use js::realm::CurrentRealm;
use js::rust::HandleObject;
use layout_api::{HTMLMediaData, MediaMetadata};
use net_traits::blob_url_store::UrlWithBlobClaim;
use net_traits::fetch::fetch_controller::FetchController;
use net_traits::image_cache::{
    ImageCache, ImageCacheResult, ImageOrMetadataAvailable, ImageResponse, PendingImageId,
};
use net_traits::request::{CredentialsMode, Destination, RequestBuilder, RequestId};
use net_traits::{
    CoreResourceThread, FetchMetadata, FetchResponseMsg, NetworkError, ResourceFetchTiming,
};
use pixels::{Snapshot, SnapshotAlphaMode, SnapshotPixelFormat};
use script_bindings::cell::DomRefCell;
use script_bindings::error::{Error, Fallible};
use servo_media::player::video::VideoFrame;
use embedder_traits::small_window::SmallWindowEvent;
use servo_base::cross_process_instant::CrossProcessInstant;
use servo_base::generic_channel::GenericCallback;
use servo_url::ServoUrl;
use stylo_atoms::Atom;
use style::attr::{AttrValue, LengthOrPercentageOrAuto};

use crate::dom::bindings::cell::AtomicSafeBorrowMut;
use crate::dom::bindings::codegen::Bindings::HTMLMediaElementBinding::{
    HTMLMediaElementConstants, HTMLMediaElementMethods,
};
use crate::dom::bindings::codegen::Bindings::PictureInPictureWindowBinding::PictureInPictureWindowMethods;
use crate::dom::bindings::codegen::Bindings::HTMLVideoElementBinding::{
    HTMLVideoElementMethods, VideoFrameCallbackMetadata, VideoFrameRequestCallback,
};
use crate::dom::bindings::callback::{ExceptionHandling, RootedCallback, TracedCallback};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::refcounted::{Trusted, TrustedPromise};
use crate::dom::bindings::reflector::DomGlobal;
use crate::dom::bindings::root::{Dom, DomRoot, LayoutDom, MutNullableDom};
use crate::dom::bindings::str::{DOMString, USVString};
use crate::dom::csp::{GlobalCspReporting, Violation};
use crate::dom::document::{AnimationFrameCallback, Document};
use crate::dom::element::attributes::storage::AttrRef;
use crate::dom::element::{AttributeMutation, Element};
use crate::dom::event::Event;
use crate::dom::eventtarget::EventTarget;
use crate::dom::globalscope::GlobalScope;
use crate::dom::html::htmlmediaelement::{HTMLMediaElement, NetworkState, ReadyState};
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::media::pictureinpictureevent::PictureInPictureEvent;
use crate::dom::media::pictureinpicturewindow::PictureInPictureWindow;
use crate::dom::media::smallwindow::{FilmOffer, SmallWindow};
use crate::dom::node::{Node, NodeDamage, NodeTraits, UnbindContext};
use crate::dom::promise::{Promise, RootedPromise};
use crate::dom::performance::performanceresourcetiming::InitiatorType;
use crate::dom::videoplaybackquality::VideoPlaybackQuality;
use crate::event_loop::document_loader::{LoadBlocker, LoadType};
use crate::fetch::fetch::RequestWithGlobalScope;
use crate::fetch::network_listener::{self, FetchResponseListener, ResourceTimingListener};
use crate::realms::enter_auto_realm;
use crate::url::ensure_blob_referenced_by_url_is_kept_alive;

/// Smaller films get no button for a small window.
const SMALLEST_OFFERED: (u32, u32) = (200, 100);

#[dom_struct]
pub(crate) struct HTMLVideoElement {
    htmlmediaelement: HTMLMediaElement,
    /// <https://html.spec.whatwg.org/multipage/#dom-video-videowidth>
    video_width: Cell<Option<u32>>,
    /// <https://html.spec.whatwg.org/multipage/#dom-video-videoheight>
    video_height: Cell<Option<u32>>,
    /// <https://html.spec.whatwg.org/multipage/#dom-video-poster>
    #[no_trace]
    poster_url: AtomicRefCell<Option<UrlWithBlobClaim>>,
    /// Incremented whenever tasks associated with this element are cancelled.
    generation_id: Cell<u32>,
    /// Load event blocker. Will block the load event while the poster frame
    /// is being fetched.
    load_blocker: DomRefCell<Option<LoadBlocker>>,
    /// A copy of the last frame
    #[no_trace]
    last_frame: DomRefCell<Option<VideoFrame>>,
    /// <https://wicg.github.io/video-rvfc/#video-frame-request-callback-list>
    frame_callbacks: DomRefCell<Vec<(u32, TracedCallback<VideoFrameRequestCallback>)>>,
    frame_callback_id: Cell<u32>,
    /// When the picture came that they will be called for, if there is one.
    #[no_trace]
    picture_shown: Cell<Option<CrossProcessInstant>>,
    /// Sanderling: the small window that this plays in, and the object that scripts have for it.
    #[no_trace]
    #[ignore_malloc_size_of = "Small"]
    small_window: RefCell<Option<Arc<SmallWindow>>>,
    small_window_object: MutNullableDom<PictureInPictureWindow>,
    /// What the page waits with for the window.
    #[ignore_malloc_size_of = "Small"]
    small_window_promise: RefCell<Option<TrustedPromise>>,
    /// While the browser has a button for it.
    #[no_trace]
    #[ignore_malloc_size_of = "Small"]
    film_offer: RefCell<Option<FilmOffer>>,
    #[cfg(feature = "webgpu")]
    #[conditional_malloc_size_of]
    /// Planar texture for WebGPU
    planar_texture: DomRefCell<Option<Rc<crate::dom::gpuexternaltexture::PlanarTexture>>>,
}

impl HTMLVideoElement {
    fn new_inherited(
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> HTMLVideoElement {
        HTMLVideoElement {
            htmlmediaelement: HTMLMediaElement::new_inherited(local_name, prefix, document),
            video_width: Cell::new(None),
            video_height: Cell::new(None),
            poster_url: Default::default(),
            generation_id: Cell::new(0),
            load_blocker: Default::default(),
            last_frame: Default::default(),
            frame_callbacks: Default::default(),
            frame_callback_id: Default::default(),
            picture_shown: Default::default(),
            small_window: Default::default(),
            small_window_object: Default::default(),
            small_window_promise: Default::default(),
            film_offer: Default::default(),
            #[cfg(feature = "webgpu")]
            planar_texture: DomRefCell::new(None),
        }
    }

    pub(crate) fn new(
        cx: &mut JSContext,
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
        proto: Option<HandleObject>,
    ) -> DomRoot<HTMLVideoElement> {
        Node::reflect_weak_referenceable_node_with_proto(
            cx,
            Rc::new(HTMLVideoElement::new_inherited(
                local_name, prefix, document,
            )),
            document,
            proto,
        )
    }

    pub(crate) fn get_video_width(&self) -> Option<u32> {
        self.video_width.get()
    }

    pub(crate) fn get_video_height(&self) -> Option<u32> {
        self.video_height.get()
    }

    pub(crate) fn set_natural_dimensions(
        &self,
        no_gc: &NoGC,
        width: Option<u32>,
        height: Option<u32>,
    ) -> bool {
        if self.video_width.get() == width && self.video_height.get() == height {
            return false;
        }

        self.video_width.set(width);
        self.video_height.set(height);
        self.update_film_offer();

        self.upcast::<Node>().dirty(no_gc, NodeDamage::Other);
        true
    }

    pub(crate) fn is_in_small_window(&self) -> bool {
        self.small_window.borrow().is_some()
    }

    /// Whether it plays there.
    pub(crate) fn tell_small_window(&self) {
        if let Some(small_window) = &*self.small_window.borrow() {
            small_window.set_paused(self.htmlmediaelement.Paused() || self.htmlmediaelement.Ended());
        }
        self.update_film_offer();
    }

    /// The page has been left, and may be kept for when the user goes back to it, or has come back.
    pub(crate) fn document_activity_changed(&self) {
        if !self.owner_document().is_fully_active() {
            self.leave_small_window(None);
        }
        self.update_film_offer();
    }

    /// Has the browser show its button while there is something to watch. Silent films without
    /// controls are decoration.
    pub(crate) fn update_film_offer(&self) {
        let media = &self.htmlmediaelement;
        let is_large = self.video_width.get().is_some_and(|width| width >= SMALLEST_OFFERED.0) &&
            self.video_height.get().is_some_and(|height| height >= SMALLEST_OFFERED.1);
        let is_watched = is_large &&
            self.owner_document().is_fully_active() &&
            !media.Paused() &&
            !media.Ended() &&
            (!media.Muted() || media.Controls()) &&
            !self.DisablePictureInPicture();
        if !is_watched && !self.is_in_small_window() {
            self.film_offer.take();
            return;
        }
        if self.film_offer.borrow().is_some() {
            return;
        }
        let global = self.owner_global();
        let this = Trusted::new(self);
        let task_source = global.task_manager().media_element_task_source().to_sendable();
        let ask = GenericCallback::new(move |_| {
            let this = this.clone();
            task_source.queue(task!(small_window_button: move |cx| {
                let this = this.root();
                if this.is_in_small_window() {
                    this.leave_small_window(None);
                } else if this.VideoWidth() > 0 && !this.DisablePictureInPicture() {
                    this.open_small_window(cx);
                }
            }));
        });
        if let Ok(ask) = ask {
            let browser = global.script_to_embedder_chan().clone();
            let offer = FilmOffer::new(self.owner_window().webview_id(), browser, ask);
            *self.film_offer.borrow_mut() = Some(offer);
        }
    }

    /// <https://w3c.github.io/picture-in-picture/#request-pip>, once that is allowed.
    pub(crate) fn open_small_window(&self, cx: &mut JSContext) -> DomRoot<PictureInPictureWindow> {
        if let Some(object) = self.small_window_object.get() &&
            self.is_in_small_window()
        {
            return object;
        }
        let document = self.owner_document();
        if let Some(other) = document.small_window_video() {
            other.leave_small_window(None);
        }
        let global = self.owner_global();
        let window = self.owner_window();
        let browser = global.script_to_embedder_chan().clone();
        let small_window = Arc::new(SmallWindow::new(window.webview_id(), browser));
        let size = (
            self.video_width.get().unwrap_or(0).max(1),
            self.video_height.get().unwrap_or(0).max(1),
        );

        let this = Trusted::new(self);
        let task_source = global.task_manager().media_element_task_source().to_sendable();
        let its_window = Arc::downgrade(&small_window);
        let events = GenericCallback::new(move |event| {
            let (Ok(event), Some(small_window)) = (event, its_window.upgrade()) else {
                return;
            };
            match event {
                SmallWindowEvent::Shown => return small_window.picture_shown(),
                SmallWindowEvent::Resized(size, _) => small_window.set_size(size),
                _ => {},
            }
            let this = this.clone();
            task_source.queue(task!(small_window_event: move |cx| {
                let this = this.root();
                let is_current = (this.small_window.borrow().as_ref())
                    .is_some_and(|current| Arc::ptr_eq(current, &small_window));
                if is_current {
                    this.handle_small_window_event(cx, event);
                }
            }));
        });
        let object = PictureInPictureWindow::new(cx, &window, (0, 0));
        self.small_window_object.set(Some(&object));
        document.set_small_window_video(Some(self));
        *self.small_window.borrow_mut() = Some(small_window.clone());
        self.htmlmediaelement.set_small_window(Some(small_window.clone()));
        if let Ok(events) = events {
            let is_paused = self.htmlmediaelement.Paused() || self.htmlmediaelement.Ended();
            small_window.open(size, is_paused, events);
        }
        object
    }

    /// The browser has said how large the window is, or that there is none: it refuses pages that the
    /// user has never touched.
    fn small_window_answered(&self, cx: &mut JSContext, is_open: bool) {
        let Some(object) = self.small_window_object.get() else {
            return;
        };
        let promise = self.small_window_promise.borrow_mut().take();
        if is_open {
            if let Some(promise) = promise {
                promise.root(cx).resolve_native(cx, &object);
            }
            let window = self.owner_window();
            let name = atom!("enterpictureinpicture");
            let event = PictureInPictureEvent::new(cx, &window, None, name, (true, false), &object);
            event.upcast::<Event>().fire(cx, self.upcast());
        } else if let Some(promise) = promise {
            let error = Error::NotAllowed(Some("There is no small window".into()));
            promise.root(cx).reject_error(cx, error);
        }
    }

    /// Takes the window away without telling the page.
    pub(crate) fn close_small_window(&self) {
        let Some(small_window) = self.small_window.borrow_mut().take() else {
            return;
        };
        small_window.close();
        self.htmlmediaelement.set_small_window(None);
        self.owner_document().set_small_window_video(None);
        if let Some(object) = self.small_window_object.get() {
            object.set_size((0, 0));
        }
        self.update_film_offer();
    }

    /// <https://w3c.github.io/picture-in-picture/#exit-pip>
    pub(crate) fn leave_small_window(&self, promise: Option<&RootedPromise>) {
        self.close_small_window();
        if let Some(waiting) = self.small_window_promise.borrow_mut().take() {
            let error = Error::NotAllowed(Some("The small window was closed again".into()));
            self.owner_global()
                .task_manager()
                .media_element_task_source()
                .queue(waiting.reject_task(error));
        }
        if let Some(object) = self.small_window_object.take() {
            self.queue_small_window_event(atom!("leavepictureinpicture"), &object, promise);
        }
    }

    fn queue_small_window_event(
        &self,
        name: Atom,
        object: &PictureInPictureWindow,
        promise: Option<&RootedPromise>,
    ) {
        let this = Trusted::new(self);
        let object = Trusted::new(object);
        let promise = promise.map(TrustedPromise::new);
        self.owner_global()
            .task_manager()
            .media_element_task_source()
            .queue(task!(small_window_changed: move |cx| {
                let this = this.root();
                let window = this.owner_window();
                let event =
                    PictureInPictureEvent::new(cx, &window, None, name, (true, false), &object.root());
                event.upcast::<Event>().fire(cx, this.upcast());
                if let Some(promise) = promise {
                    promise.root(cx).resolve_native(cx, &());
                }
            }));
    }

    fn handle_small_window_event(&self, cx: &mut JSContext, event: SmallWindowEvent) {
        match event {
            SmallWindowEvent::Resized(_, size) => {
                if let Some(object) = self.small_window_object.get() {
                    let is_first = object.Width() == 0;
                    if object.set_size(size) && !is_first {
                        object.upcast::<EventTarget>().fire_event(cx, atom!("resize"));
                    }
                    if is_first {
                        self.small_window_answered(cx, true);
                    }
                }
                // A film that stands still sends no more.
                if let Some(small_window) = &*self.small_window.borrow() &&
                    let Some(frame) = self.htmlmediaelement.get_current_frame()
                {
                    small_window.show(&frame, true);
                }
            },
            SmallWindowEvent::Shown => {},
            SmallWindowEvent::PlayOrPause => {
                let media = &self.htmlmediaelement;
                if media.Paused() || media.Ended() {
                    let mut realm = enter_auto_realm(cx, self);
                    media.Play(&mut realm.current_realm());
                } else {
                    media.Pause(cx);
                }
            },
            SmallWindowEvent::Closed(is_back_on_page) => {
                if self.small_window_object.get().is_some_and(|object| object.Width() == 0) {
                    self.small_window_answered(cx, false);
                    self.close_small_window();
                    self.small_window_object.set(None);
                    return;
                }
                self.leave_small_window(None);
                if !is_back_on_page {
                    self.htmlmediaelement.Pause(cx);
                }
            },
        }
    }

    /// Another picture has come.
    pub(crate) fn picture_shown(&self) {
        if self.frame_callbacks.borrow().is_empty() {
            return;
        }
        if self.picture_shown.replace(Some(CrossProcessInstant::now())).is_none() {
            let callback = AnimationFrameCallback::VideoFrame { video: Dom::from_ref(self) };
            self.owner_document().request_animation_frame(callback);
        }
    }

    /// <https://wicg.github.io/video-rvfc/#video-rvfc-procedures>
    pub(crate) fn run_frame_callbacks(&self, cx: &mut JSContext, now: f64) {
        let Some(shown) = self.picture_shown.take() else {
            return;
        };
        let (presented_frames, media_time) = self.htmlmediaelement.shown();
        let time = self.global().performance(cx).to_dom_high_res_time_stamp(shown);
        // One may take back another, and those that are added wait for the next picture.
        let ids: Vec<u32> = self.frame_callbacks.borrow().iter().map(|(id, _)| *id).collect();
        for id in ids {
            let mut callbacks = self.frame_callbacks.borrow_mut();
            let Some(index) = callbacks.iter().position(|(other, _)| *other == id) else {
                continue;
            };
            let callback = callbacks.remove(index).1.root(cx);
            drop(callbacks);
            let metadata = VideoFrameCallbackMetadata {
                presentationTime: time,
                expectedDisplayTime: Finite::wrap(now),
                width: self.video_width.get().unwrap_or(0),
                height: self.video_height.get().unwrap_or(0),
                mediaTime: Finite::wrap(media_time),
                presentedFrames: presented_frames,
                processingDuration: None,
            };
            let _ = callback.Call__(cx, Finite::wrap(now), &metadata, ExceptionHandling::Report);
        }
    }

    /// Gets the copy of the video frame at the current playback position,
    /// if that is available, or else (e.g. when the video is seeking or buffering)
    /// its previous appearance, if any.
    pub(crate) fn get_current_frame_data(&self) -> Option<Snapshot> {
        self.htmlmediaelement.read_by_script();
        let frame = self.htmlmediaelement.get_current_frame();
        if frame.is_some() {
            *self.last_frame.borrow_mut() = frame;
        }

        match self.last_frame.borrow().as_ref() {
            Some(frame) => {
                let size = Size2D::new(frame.get_width() as u32, frame.get_height() as u32);
                if !frame.is_gl_texture() {
                    // Sanderling: only see-through videos do not come as planes.
                    let alpha_mode = SnapshotAlphaMode::Transparent {
                        premultiplied: frame.planes().is_none(),
                    };

                    Some(Snapshot::from_vec(
                        size.cast(),
                        SnapshotPixelFormat::BGRA,
                        alpha_mode,
                        frame.to_bgra(),
                    ))
                } else {
                    // XXX(victor): here we only have the GL texture ID.
                    Some(Snapshot::cleared(size.cast()))
                }
            },
            None => None,
        }
    }

    #[cfg(feature = "webgpu")]
    pub(crate) fn planar_video_for_webgpu(
        &self,
        device: &crate::dom::types::GPUDevice,
    ) -> Fallible<(
        Size2D<u32>,
        Option<Rc<crate::dom::gpuexternaltexture::PlanarTexture>>,
    )> {
        use crate::dom::gpuexternaltexture::PlanarTexture;
        // 1. If source is not origin-clean, throw a SecurityError and return.
        if !self.origin_is_clean() {
            return Err(script_bindings::error::Error::Security(Some(
                "Source is not origin-clean".to_string(),
            )));
        }
        // 2. Let usability be ? check the usability of the image argument(source).
        if !self.is_usable() {
            // 3. If usability is not good:
            // Generate a validation error.
            // Return an invalidated GPUExternalTexture.
            Ok((Size2D::zero(), None))
        } else {
            // 4. Let data be the result of converting the current image contents of source into the color space descriptor.colorSpace with unpremultiplied alpha.
            let mut planar_texture = self.planar_texture.borrow_mut();
            match planar_texture.as_ref() {
                Some(planar_texture) => {
                    if planar_texture.is_expired() &&
                        let Some(snapshot) = self.get_current_frame_data()
                    {
                        planar_texture.update(snapshot);
                    }
                },
                None => {
                    *planar_texture = self.get_current_frame_data().map(|snapshot| {
                        Rc::new(PlanarTexture::new(device.channel(), device, snapshot))
                    });
                },
            };
            Ok((
                planar_texture
                    .as_ref()
                    .map(|pt| pt.size())
                    .unwrap_or_default(),
                planar_texture.as_ref().cloned(),
            ))
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#poster-frame>
    fn update_poster_frame(&self, cx: &mut JSContext, poster_attribute: Option<&str>) {
        // Step 1. If there is an existing instance of this algorithm running
        // for this video element, abort that instance of this algorithm without
        // changing the poster frame.
        self.generation_id.set(self.generation_id.get() + 1);

        // Step 2. If the poster attribute's value is the empty string or
        // if the attribute is absent, then there is no poster frame; return.
        *self.poster_url.safe_borrow_mut(cx.no_gc()) = None;
        // Sanderling: Documents that are never shown load nothing, see `adopting_steps`.
        let is_shown = self.owner_document().has_browsing_context();
        let Some(url) =
            poster_attribute.filter(|poster_attribute| !poster_attribute.is_empty() && is_shown)
        else {
            self.htmlmediaelement.set_poster_frame(cx.no_gc(), None);
            return;
        };

        // Step 3. Let url be the result of encoding-parsing a URL given
        // the poster attribute's value, relative to the element's node
        // document.
        // Step 4. If url is failure, then return. There is no poster frame.
        let global = self.owner_global();
        let Ok(poster_url) = self
            .owner_document()
            .encoding_parse_a_url(url)
            .map(|url| ensure_blob_referenced_by_url_is_kept_alive(&global, url))
        else {
            self.htmlmediaelement.set_poster_frame(cx.no_gc(), None);
            return;
        };
        *self.poster_url.safe_borrow_mut(cx.no_gc()) = Some(poster_url.clone());

        // We use the image cache for poster frames so we save as much
        // network activity as possible.
        let window = self.owner_window();
        let image_cache = window.image_cache();
        let cache_result = image_cache.get_cached_image_status(
            poster_url.url(),
            window.origin().immutable(),
            None,
        );

        let id = match cache_result {
            ImageCacheResult::Available(ImageOrMetadataAvailable::ImageAvailable {
                image,
                url,
                ..
            }) => {
                self.process_image_response(cx, ImageResponse::Loaded(image, url));
                return;
            },
            ImageCacheResult::Available(ImageOrMetadataAvailable::MetadataAvailable(_, id)) => id,
            ImageCacheResult::ReadyForRequest(id) => {
                self.do_fetch_poster_frame(cx, poster_url, id);
                id
            },
            ImageCacheResult::FailedToLoadOrDecode => {
                self.process_image_response(cx, ImageResponse::FailedToLoadOrDecode);
                return;
            },
            ImageCacheResult::Pending(id) => id,
        };

        let trusted_node = Trusted::new(self);
        let generation = self.generation_id();
        window.register_image_cache_listener(id, move |response, cx| {
            let element = trusted_node.root();

            // Ignore any image response for a previous request that has been discarded.
            if generation != element.generation_id() {
                return;
            }
            element.process_image_response(cx, response.response);
        });
    }

    /// <https://html.spec.whatwg.org/multipage/#poster-frame>
    fn do_fetch_poster_frame(
        &self,
        cx: &mut JSContext,
        poster_url: UrlWithBlobClaim,
        id: PendingImageId,
    ) {
        // Step 5. Let request be a new request whose URL is url, client is the element's node
        // document's relevant settings object, destination is "image", initiator type is "video",
        // credentials mode is "include", and whose use-URL-credentials flag is set.
        let document = self.owner_document();
        let global = self.owner_global();
        let request = RequestBuilder::new(
            Some(document.webview_id()),
            poster_url.clone(),
            global.get_referrer(),
        )
        .destination(Destination::Image)
        .credentials_mode(CredentialsMode::Include)
        .use_url_credentials(true)
        .with_global_scope(&global);

        // Step 6. Fetch request. This must delay the load event of the element's node document.
        // This delay must be independent from the ones created by HTMLMediaElement during
        // its media load algorithm, otherwise a code like
        // <video poster="poster.png"></video>
        // (which triggers no media load algorithm unless a explicit call to .load() is done)
        // will block the document's load event forever.
        let blocker = &self.load_blocker;
        LoadBlocker::terminate(cx, blocker);
        let document = self.owner_document();
        *blocker.safe_borrow_mut(cx.no_gc()) = Some(LoadBlocker::new(
            &document,
            LoadType::Image(poster_url.url()),
        ));

        let context = PosterFrameFetchContext::new(
            self,
            poster_url.url(),
            id,
            request.id,
            self.global().core_resource_thread(),
        );
        self.owner_document().fetch_background(request, context);
    }

    fn generation_id(&self) -> u32 {
        self.generation_id.get()
    }

    /// <https://html.spec.whatwg.org/multipage/#poster-frame>
    fn process_image_response(&self, cx: &mut JSContext, response: ImageResponse) {
        // Step 7. If an image is thus obtained, the poster frame is that image.
        // Otherwise, there is no poster frame.
        match response {
            ImageResponse::Loaded(image, url) => {
                debug!("Loaded poster image for video element: {:?}", url);
                match image.as_raster_image() {
                    Some(image) => self
                        .htmlmediaelement
                        .set_poster_frame(cx.no_gc(), Some(image)),
                    None => warn!("Vector images are not yet supported in video poster"),
                }
                LoadBlocker::terminate(cx, &self.load_blocker);
            },
            ImageResponse::MetadataLoaded(..) => {},
            // The image cache may have loaded a placeholder for an invalid poster url
            ImageResponse::FailedToLoadOrDecode => {
                self.htmlmediaelement.set_poster_frame(cx.no_gc(), None);
                // A failed load should unblock the document load.
                LoadBlocker::terminate(cx, &self.load_blocker);
            },
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#check-the-usability-of-the-image-argument>
    pub(crate) fn is_usable(&self) -> bool {
        !matches!(
            self.htmlmediaelement.get_ready_state(),
            ReadyState::HaveNothing | ReadyState::HaveMetadata
        )
    }

    pub(crate) fn origin_is_clean(&self) -> bool {
        self.htmlmediaelement.origin_is_clean()
    }

    pub(crate) fn is_network_state_empty(&self) -> bool {
        self.htmlmediaelement.network_state() == NetworkState::Empty
    }
}

impl HTMLVideoElementMethods<crate::DomTypeHolder> for HTMLVideoElement {
    /// <https://w3c.github.io/picture-in-picture/#dom-htmlvideoelement-requestpictureinpicture>
    fn RequestPictureInPicture(&self, cx: &mut CurrentRealm) -> RootedPromise {
        let promise = Promise::new_in_realm(cx);
        let refuse = |reason: &str| Error::InvalidState(Some(reason.into()));
        let document = self.owner_document();
        let error = if !document.is_fully_active() {
            Some(refuse("The document is not active"))
        } else if self.htmlmediaelement.ReadyState() == HTMLMediaElementConstants::HAVE_NOTHING {
            Some(refuse("The video has not loaded yet"))
        } else if self.VideoWidth() == 0 || self.VideoHeight() == 0 {
            Some(refuse("The video has no pictures"))
        } else if self.DisablePictureInPicture() {
            Some(refuse("The video has the attribute disablePictureInPicture"))
        } else if document.small_window_video().is_none() &&
            !self.owner_window().has_transient_activation()
        {
            Some(Error::NotAllowed(Some("Only after a click or a key".into())))
        } else {
            None
        };
        match error {
            Some(error) => promise.reject_error(cx, error),
            None => {
                let object = self.open_small_window(cx);
                if object.Width() == 0 && self.small_window_promise.borrow().is_none() {
                    *self.small_window_promise.borrow_mut() = Some(TrustedPromise::new(&promise));
                } else {
                    promise.resolve_native(cx, &object);
                }
            },
        }
        promise
    }

    // https://w3c.github.io/picture-in-picture/#dom-htmlvideoelement-onenterpictureinpicture
    event_handler!(
        enterpictureinpicture,
        GetOnenterpictureinpicture,
        SetOnenterpictureinpicture
    );

    // https://w3c.github.io/picture-in-picture/#dom-htmlvideoelement-onleavepictureinpicture
    event_handler!(
        leavepictureinpicture,
        GetOnleavepictureinpicture,
        SetOnleavepictureinpicture
    );

    /// <https://w3c.github.io/picture-in-picture/#dom-htmlvideoelement-disablepictureinpicture>
    fn DisablePictureInPicture(&self) -> bool {
        self.upcast::<Element>()
            .has_attribute(&LocalName::from("disablepictureinpicture"))
    }

    fn SetDisablePictureInPicture(&self, cx: &mut JSContext, value: bool) {
        self.upcast::<Element>()
            .set_bool_attribute(cx, &LocalName::from("disablepictureinpicture"), value);
    }

    // https://html.spec.whatwg.org/multipage/#dom-video-playsinline
    fn PlaysInline(&self) -> bool {
        self.upcast::<Element>()
            .has_attribute(&LocalName::from("playsinline"))
    }

    fn SetPlaysInline(&self, cx: &mut JSContext, value: bool) {
        self.upcast::<Element>()
            .set_bool_attribute(cx, &LocalName::from("playsinline"), value);
    }

    // <https://html.spec.whatwg.org/multipage/#dom-video-width>
    make_dimension_uint_getter!(Width, "width");

    // <https://html.spec.whatwg.org/multipage/#dom-video-width>
    make_dimension_uint_setter!(SetWidth, "width");

    // <https://html.spec.whatwg.org/multipage/#dom-video-height>
    make_dimension_uint_getter!(Height, "height");

    // <https://html.spec.whatwg.org/multipage/#dom-video-height>
    make_dimension_uint_setter!(SetHeight, "height");

    /// <https://html.spec.whatwg.org/multipage/#dom-video-videowidth>
    fn VideoWidth(&self) -> u32 {
        if self.htmlmediaelement.get_ready_state() == ReadyState::HaveNothing {
            return 0;
        }
        self.video_width.get().unwrap_or(0)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-video-videoheight>
    fn VideoHeight(&self) -> u32 {
        if self.htmlmediaelement.get_ready_state() == ReadyState::HaveNothing {
            return 0;
        }
        self.video_height.get().unwrap_or(0)
    }

    // https://html.spec.whatwg.org/multipage/#dom-video-poster
    make_url_getter!(Poster, "poster");

    // https://html.spec.whatwg.org/multipage/#dom-video-poster
    make_url_setter!(SetPoster, "poster");

    /// <https://w3c.github.io/media-playback-quality/#dom-htmlvideoelement-getvideoplaybackquality>
    fn GetVideoPlaybackQuality(&self, cx: &mut JSContext) -> DomRoot<VideoPlaybackQuality> {
        let (total, dropped) = self.htmlmediaelement.frame_counts();
        VideoPlaybackQuality::new(cx, &self.owner_window(), total, dropped)
    }

    /// <https://wicg.github.io/video-rvfc/#dom-htmlvideoelement-requestvideoframecallback>
    fn RequestVideoFrameCallback(
        &self,
        callback: RootedCallback<VideoFrameRequestCallback>,
    ) -> u32 {
        let id = self.frame_callback_id.get().wrapping_add(1);
        self.frame_callback_id.set(id);
        self.frame_callbacks.borrow_mut().push((id, callback.to_traced()));
        id
    }

    /// <https://wicg.github.io/video-rvfc/#dom-htmlvideoelement-cancelvideoframecallback>
    fn CancelVideoFrameCallback(&self, handle: u32) {
        self.frame_callbacks.borrow_mut().retain(|(id, _)| *id != handle);
    }

    // For testing purposes only. This is not an event from
    // https://html.spec.whatwg.org/multipage/#dom-video-poster
    event_handler!(postershown, GetOnpostershown, SetOnpostershown);
}

impl VirtualMethods for HTMLVideoElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<HTMLMediaElement>() as &dyn VirtualMethods)
    }

    fn attribute_mutated(
        &self,
        cx: &mut JSContext,
        attr: AttrRef<'_>,
        mutation: AttributeMutation,
    ) {
        self.super_type()
            .unwrap()
            .attribute_mutated(cx, attr, mutation);

        if attr.local_name() == &local_name!("poster") {
            if let Some(new_value) = mutation.new_value(attr) {
                self.update_poster_frame(cx, Some(&new_value))
            } else {
                self.update_poster_frame(cx, None)
            }
        };
    }

    fn adopting_steps(&self, cx: &mut JSContext, old_doc: &Document) {
        self.super_type().unwrap().adopting_steps(cx, old_doc);
        if !old_doc.has_browsing_context() {
            let poster = (self.upcast::<Element>()).get_string_attribute(&local_name!("poster"));
            self.update_poster_frame(cx, Some(&poster.str()));
        }
    }

    fn unbind_from_tree(&self, cx: &mut JSContext, context: &UnbindContext) {
        self.super_type().unwrap().unbind_from_tree(cx, context);
        if context.tree_connected {
            self.leave_small_window(None);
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
        match name {
            &local_name!("width") | &local_name!("height") => {
                AttrValue::from_dimension(value.into())
            },
            _ => self
                .super_type()
                .unwrap()
                .parse_plain_attribute(name, value),
        }
    }
}

struct PosterFrameFetchContext {
    /// Reference to the script thread image cache.
    image_cache: Arc<dyn ImageCache>,
    /// The element that initiated the request.
    elem: Trusted<HTMLVideoElement>,
    /// The cache ID for this request.
    id: PendingImageId,
    /// True if this response is invalid and should be ignored.
    cancelled: bool,
    /// Url for the resource
    url: ServoUrl,
    /// A [`FetchController`] for this request.
    fetch_controller: FetchController,
}

impl FetchResponseListener for PosterFrameFetchContext {
    fn process_request_body(&mut self, _: &GlobalScope, _: RequestId) {
        self.fetch_controller.ignore()
    }

    fn process_response(
        &mut self,
        _: &mut JSContext,
        _: &GlobalScope,
        request_id: RequestId,
        metadata: Result<FetchMetadata, NetworkError>,
    ) {
        // A network error is already handled in `notify_pending_response`,
        // so no need to start the abort procedure.
        let status_is_bad = metadata
            .as_ref()
            .is_ok_and(|fetch_metadata| !fetch_metadata.metadata().status.in_range(200..300));

        self.image_cache.notify_pending_response(
            self.id,
            FetchResponseMsg::ProcessResponse(request_id, metadata),
        );

        if status_is_bad {
            self.cancelled = true;
            self.fetch_controller.abort();
        }
    }

    fn process_response_chunk(
        &mut self,
        _: &mut JSContext,
        _: &GlobalScope,
        request_id: RequestId,
        payload: Bytes,
    ) {
        if self.cancelled {
            // An error was received previously, skip processing the payload.
            return;
        }

        self.image_cache.notify_pending_response(
            self.id,
            FetchResponseMsg::ProcessResponseChunk(request_id, payload.into()),
        );
    }

    fn process_response_eof(
        self,
        cx: &mut JSContext,
        global: &GlobalScope,
        request_id: RequestId,
        response: Result<(), NetworkError>,
        timing: ResourceFetchTiming,
    ) {
        self.image_cache.notify_pending_response(
            self.id,
            FetchResponseMsg::ProcessResponseEOF(request_id, response.clone(), timing.clone()),
        );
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

    fn process_content_length(&mut self, request_id: RequestId, size: usize) {
        self.image_cache.notify_pending_response(
            self.id,
            FetchResponseMsg::ProcessContentLength(request_id, size),
        );
    }
}

impl ResourceTimingListener for PosterFrameFetchContext {
    fn resource_timing_information(&self) -> (InitiatorType, ServoUrl) {
        let initiator_type =
            InitiatorType::LocalName(self.elem.root().upcast::<Element>().local_name().clone());
        (initiator_type, self.url.clone())
    }
}

impl PosterFrameFetchContext {
    fn new(
        elem: &HTMLVideoElement,
        url: ServoUrl,
        id: PendingImageId,
        request_id: RequestId,
        core_resource_thread: CoreResourceThread,
    ) -> PosterFrameFetchContext {
        let window = elem.owner_window();
        PosterFrameFetchContext {
            image_cache: window.image_cache(),
            elem: Trusted::new(elem),
            id,
            cancelled: false,
            url,
            fetch_controller: FetchController::new(request_id, false, core_resource_thread),
        }
    }
}

impl LayoutDom<'_, HTMLVideoElement> {
    pub(crate) fn data(self) -> HTMLMediaData {
        let video = self.unsafe_get();

        // Get the current frame being rendered.
        let current_frame = video.htmlmediaelement.get_current_frame_to_present();

        // This value represents the natural width and height of the video.
        // It may exist even if there is no current frame (for example, after the
        // metadata of the video is loaded).
        let metadata = video
            .get_video_width()
            .zip(video.get_video_height())
            .map(|(width, height)| MediaMetadata { width, height });

        HTMLMediaData {
            current_frame,
            metadata,
            poster_or_src_url: if video.htmlmediaelement.show_poster() {
                video.poster_url.borrow().as_ref().map(|url| url.url())
            } else {
                video.htmlmediaelement.current_src_url()
            },
        }
    }

    pub(crate) fn width(self) -> LengthOrPercentageOrAuto {
        self.upcast::<Element>()
            .get_attr_for_layout(&ns!(), &local_name!("width"))
            .map(AttrValue::as_dimension)
            .cloned()
            .unwrap_or(LengthOrPercentageOrAuto::Auto)
    }

    pub(crate) fn height(self) -> LengthOrPercentageOrAuto {
        self.upcast::<Element>()
            .get_attr_for_layout(&ns!(), &local_name!("height"))
            .map(AttrValue::as_dimension)
            .cloned()
            .unwrap_or(LengthOrPercentageOrAuto::Auto)
    }
}
