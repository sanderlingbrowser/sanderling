/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

#![cfg_attr(crown, allow(crown::jscontext_first_arg))]

use std::cell::Cell;

use app_units::Au;
use embedder_traits::{
    ClipboardAction, ContextMenuAction, ContextMenuElementInformation,
    ContextMenuElementInformationFlags, ContextMenuItem, ContextMenuRequest, EmbedderControlId,
    EmbedderControlRequest, EmbedderControlResponse, EmbedderMsg, PipelineRect, TooltipRequest,
    WorldDocumentId,
};
use euclid::{Point2D, Rect, Size2D};
use js::context::JSContext;
use net_traits::CoreResourceMsg;
use net_traits::filemanager_thread::FileManagerThreadMsg;
use layout_api::HitTestFlags;
use rustc_hash::FxHashMap;
use script_bindings::cell::DomRefCell;
use script_bindings::codegen::GenericBindings::HTMLAnchorElementBinding::HTMLAnchorElementMethods;
use script_bindings::codegen::GenericBindings::HTMLImageElementBinding::HTMLImageElementMethods;
use script_bindings::codegen::GenericBindings::HistoryBinding::HistoryMethods;
use script_bindings::codegen::GenericBindings::WindowBinding::WindowMethods;
use script_bindings::inheritance::Castable;
use script_bindings::root::{Dom, DomRoot};
use servo_base::Epoch;
use servo_base::generic_channel::GenericSend;
use servo_url::ServoUrl;
use style::values::computed::Image;
use style_traits::CSSPixel;

use crate::dom::activation::Activatable;
use crate::dom::bindings::codegen::Bindings::HTMLVideoElementBinding::HTMLVideoElementMethods;
use crate::dom::bindings::trace::NoTrace;
use crate::dom::inputevent::HitTestResult;
use crate::dom::iterators::ShadowIncluding;
use crate::dom::links::htmlhyperlinkelementutils::HyperlinkElementTraits;
use crate::dom::node::{Node, NodeTraits};
use crate::dom::spelling::Misspelling;
use crate::dom::types::{
    Element, HTMLAnchorElement, HTMLBodyElement, HTMLElement, HTMLHtmlElement, HTMLImageElement,
    HTMLInputElement, HTMLMediaElement, HTMLSelectElement, HTMLTextAreaElement, HTMLVideoElement,
    Window,
};
use crate::messaging::MainThreadScriptMsg;

#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) enum ControlElement {
    Select(Dom<HTMLSelectElement>),
    ColorInput(Dom<HTMLInputElement>),
    FileInput(Dom<HTMLInputElement>),
    /// Sanderling: what files were dropped on.
    Drop(Dom<Element>),
    Ime(Dom<HTMLElement>),
    ContextMenu(ContextMenuNodes),
    Tooltip(Dom<HTMLElement>),
}

impl ControlElement {
    fn node(&self) -> &Node {
        match self {
            ControlElement::Select(element) => element.upcast::<Node>(),
            ControlElement::ColorInput(element) => element.upcast::<Node>(),
            ControlElement::FileInput(element) => element.upcast::<Node>(),
            ControlElement::Drop(element) => element.upcast::<Node>(),
            ControlElement::Ime(element) => element.upcast::<Node>(),
            ControlElement::ContextMenu(context_menu_nodes) => &context_menu_nodes.node,
            ControlElement::Tooltip(element) => element.upcast::<Node>(),
        }
    }
}

impl js::gc::Rootable for ControlElement {}

#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct DocumentEmbedderControls {
    /// The [`Window`] element for this [`DocumentUserInterfaceElements`].
    window: Dom<Window>,
    /// The id of the next user interface element that the `Document` requests that the
    /// embedder show. This is used to track user interface elements in the API.
    #[no_trace]
    user_interface_element_index: Cell<Epoch>,
    /// A map of visible user interface elements.
    visible_elements: DomRefCell<FxHashMap<NoTrace<Epoch>, ControlElement>>,
}

impl DocumentEmbedderControls {
    pub fn new(window: &Window) -> Self {
        Self {
            window: Dom::from_ref(window),
            user_interface_element_index: Default::default(),
            visible_elements: Default::default(),
        }
    }

    /// Generate the next unused [`EmbedderControlId`]. This method is only needed for some older
    /// types of controls that are still being migrated, and it will eventually be removed.
    pub(crate) fn next_control_id(&self) -> EmbedderControlId {
        let index = self.user_interface_element_index.get();
        self.user_interface_element_index.set(index.next());
        EmbedderControlId {
            webview_id: self.window.webview_id(),
            pipeline_id: self.window.pipeline_id(),
            index,
        }
    }

    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    pub(crate) fn show_embedder_control(
        &self,
        cx: &mut JSContext,
        element: ControlElement,
        request: EmbedderControlRequest,
        point: Option<Point2D<Au, CSSPixel>>,
    ) -> EmbedderControlId {
        if !matches!(element, ControlElement::Tooltip(..)) {
            self.hide_tooltip();
        }

        let id = self.next_control_id();
        let rect = point
            .map(|point| Rect::new(point, Size2D::zero()))
            .unwrap_or_else(|| {
                element
                    .node()
                    .upcast::<Node>()
                    .border_box(cx)
                    .unwrap_or_default()
            });

        self.visible_elements
            .borrow_mut()
            .insert(id.index.into(), element);

        let rect = PipelineRect {
            rect,
            pipeline_id: self.window.pipeline_id(),
        };
        self.send_embedder_control_request(request, id, rect);
        id
    }

    fn send_embedder_control_request(
        &self,
        request: EmbedderControlRequest,
        id: EmbedderControlId,
        rect: PipelineRect,
    ) {
        match request {
            EmbedderControlRequest::SelectElement(..) |
            EmbedderControlRequest::ColorPicker(..) |
            EmbedderControlRequest::InputMethod(..) |
            EmbedderControlRequest::Tooltip(..) |
            EmbedderControlRequest::ContextMenu(..) => self
                .window
                .send_to_embedder(EmbedderMsg::ShowEmbedderControl(id, rect, request)),
            EmbedderControlRequest::FilePicker(file_picker_request) => {
                let main_thread_sender = self.window.main_thread_script_chan().clone();
                let callback =
                    profile_traits::generic_callback::GenericCallback::new(move |result| {
                        let Ok(embedder_control_response) = result else {
                            return;
                        };
                        if let Err(error) = main_thread_sender.send(
                            MainThreadScriptMsg::ForwardEmbedderControlResponseFromFileManager(
                                id,
                                embedder_control_response,
                            ),
                        ) {
                            warn!("Could not send FileManager response to main thread: {error}")
                        }
                    })
                    .expect("Could not create callback");
                self.window
                    .as_global_scope()
                    .resource_threads()
                    .sender()
                    .send(CoreResourceMsg::ToFileManager(
                        FileManagerThreadMsg::SelectFiles(id, file_picker_request, callback),
                    ))
                    .unwrap();
            },
        }
    }

    pub(crate) fn hide_all_embedder_controls(&self) {
        self.hide_embedder_controls_given(|_| false)
    }

    pub(crate) fn hide_embedder_control_for_element(&self, element: &Element) {
        self.hide_embedder_controls_given(|control_element| {
            control_element.node() != element.upcast()
        })
    }

    fn hide_embedder_controls_given<Callback>(&self, callback: Callback)
    where
        Callback: Fn(&ControlElement) -> bool,
    {
        self.visible_elements
            .borrow_mut()
            .retain(|index, control_element| {
                if callback(control_element) {
                    return true;
                }
                let id = EmbedderControlId {
                    webview_id: self.window.webview_id(),
                    pipeline_id: self.window.pipeline_id(),
                    index: index.0,
                };
                self.window
                    .send_to_embedder(EmbedderMsg::HideEmbedderControl(id));
                false
            });
    }

    pub(crate) fn handle_embedder_control_response(
        &self,
        cx: &mut JSContext,
        id: EmbedderControlId,
        response: EmbedderControlResponse,
    ) {
        assert_eq!(self.window.pipeline_id(), id.pipeline_id);
        assert_eq!(self.window.webview_id(), id.webview_id);

        rooted!(&in(cx) let visible_element = self.visible_elements.borrow_mut().remove(&id.index.into()));

        let Some(element) = &*visible_element else {
            return;
        };

        // Never process embedder responses on inactive `Document`s.
        if !element.node().owner_doc().is_active() {
            return;
        }

        match (element, response) {
            (
                ControlElement::Select(select_element),
                EmbedderControlResponse::SelectElement(response),
            ) => {
                select_element.handle_embedder_response(cx, response);
            },
            (
                ControlElement::ColorInput(input_element),
                EmbedderControlResponse::ColorPicker(response),
            ) => {
                input_element.handle_color_picker_response(cx, response);
            },
            (
                ControlElement::FileInput(input_element),
                EmbedderControlResponse::FilePicker(response),
            ) => {
                input_element.handle_file_picker_response(cx, response);
            },
            (ControlElement::Drop(element), EmbedderControlResponse::FilePicker(response)) => {
                element
                    .owner_document()
                    .event_handler()
                    .drop_files(cx, element, response.unwrap_or_default());
            },
            (
                ControlElement::ContextMenu(context_menu_nodes),
                EmbedderControlResponse::ContextMenu(action),
            ) => {
                self.hide_tooltip();
                context_menu_nodes.handle_context_menu_action(action, cx);
            },
            (
                ControlElement::ContextMenu(context_menu_nodes),
                EmbedderControlResponse::CorrectSpelling(word),
            ) => {
                if let Some(misspelling) = &context_menu_nodes.misspelling {
                    misspelling.correct(cx, &word);
                }
            },
            (_, _) => unreachable!(
                "The response to a form control should always match it's originating type."
            ),
        }
    }

    pub(crate) fn show_context_menu(&self, cx: &mut JSContext, hit_test_result: &HitTestResult) {
        {
            let mut visible_elements = self.visible_elements.borrow_mut();
            visible_elements.retain(|index, control_element| {
                if matches!(control_element, ControlElement::ContextMenu(..)) {
                    let id = EmbedderControlId {
                        webview_id: self.window.webview_id(),
                        pipeline_id: self.window.pipeline_id(),
                        index: index.0,
                    };
                    self.window
                        .send_to_embedder(EmbedderMsg::HideEmbedderControl(id));
                    false
                } else {
                    true
                }
            });
        }

        let mut anchor_element = None;
        let mut image_element = None;
        let mut media_element: Option<DomRoot<HTMLMediaElement>> = None;
        for node in hit_test_result
            .node
            .inclusive_ancestors(ShadowIncluding::Yes)
        {
            if anchor_element.is_none() &&
                let Some(candidate_anchor_element) = node.downcast::<HTMLAnchorElement>() &&
                candidate_anchor_element.is_instance_activatable()
            {
                anchor_element = Some(DomRoot::from_ref(candidate_anchor_element));
            }

            if media_element.is_none() &&
                let Some(candidate_media_element) = node.downcast::<HTMLMediaElement>()
            {
                media_element = Some(DomRoot::from_ref(candidate_media_element))
            }

            if image_element.is_none() &&
                let Some(candidate_image_element) = node.downcast::<HTMLImageElement>() &&
                !is_spacer(candidate_image_element)
            {
                image_element = Some(DomRoot::from_ref(candidate_image_element))
            }
        }

        // Sanderling: sites lay links, buttons and shades over their pictures and videos.
        let mut background_url = None;
        if image_element.is_none() && media_element.is_none() {
            match self.media_below(cx, hit_test_result) {
                Some(Below::Image(element)) => image_element = Some(element),
                Some(Below::Media(element)) => media_element = Some(element),
                Some(Below::Background(url)) => background_url = Some(url),
                None => {},
            }
        }

        let mut info = ContextMenuElementInformation::default();
        let mut items = Vec::new();
        if let Some(anchor_element) = anchor_element.as_ref() {
            info.flags.insert(ContextMenuElementInformationFlags::Link);
            info.link_url = anchor_element
                .full_href_url_for_user_interface()
                .map(ServoUrl::into_url);

            items.extend(vec![
                ContextMenuItem::Item {
                    label: "Open Link in New View".into(),
                    action: ContextMenuAction::OpenLinkInNewWebView,
                    enabled: true,
                },
                ContextMenuItem::Item {
                    label: "Copy Link".into(),
                    action: ContextMenuAction::CopyLink,
                    enabled: true,
                },
                ContextMenuItem::Separator,
            ]);
        }

        if image_element.is_some() || background_url.is_some() {
            info.flags.insert(ContextMenuElementInformationFlags::Image);
            info.image_url = image_element
                .as_ref()
                .and_then(|element| element.full_image_url_for_user_interface())
                .or(background_url)
                .map(ServoUrl::into_url);

            items.extend(vec![
                ContextMenuItem::Item {
                    label: "Open Image in New View".into(),
                    action: ContextMenuAction::OpenImageInNewView,
                    enabled: true,
                },
                ContextMenuItem::Item {
                    label: "Copy Image Link".into(),
                    action: ContextMenuAction::CopyImageLink,
                    enabled: true,
                },
                ContextMenuItem::Separator,
            ]);
        }

        let document = self.window.Document();
        let editing_context = document.editing_context(cx.no_gc(), &hit_test_result.node);

        let has_selection = editing_context.has_uncollapsed_selection();
        if has_selection {
            info.flags
                .insert(ContextMenuElementInformationFlags::Selection);
        }

        // Sanderling: what extensions want to know, and what can be read aloud. Nobody may read what
        // a password field hides.
        if has_selection && editing_context.copying_enabled() {
            const LONGEST: usize = 200_000;
            info.selection = editing_context
                .selection_content(cx)
                .map(|text| text.chars().take(LONGEST).collect());
        }
        let url = document.url().into_url();
        if self.window.is_top_level() {
            info.page_url = Some(url);
        } else {
            info.frame = Some((WorldDocumentId(self.window.pipeline_id()), url));
        }
        let video_element = media_element.as_ref().and_then(|media_element| {
            let video = media_element.downcast::<HTMLVideoElement>()?;
            let can_be_small = video.VideoWidth() > 0 && !video.DisablePictureInPicture();
            can_be_small.then(|| DomRoot::from_ref(video))
        });
        if let Some(video_element) = &video_element {
            let label = match video_element.is_in_small_window() {
                true => "Close small window",
                false => "Play in a small window",
            };
            items.extend([
                ContextMenuItem::Item {
                    label: label.into(),
                    action: ContextMenuAction::SmallWindow,
                    enabled: true,
                },
                ContextMenuItem::Separator,
            ]);
        }
        if let Some(media_element) = media_element {
            if media_element.is_stream() {
                info.flags
                    .insert(ContextMenuElementInformationFlags::Stream);
            }
            let url = media_element.current_src_url().map(ServoUrl::into_url);
            if media_element.is::<HTMLVideoElement>() {
                info.video_url = url;
            } else {
                info.audio_url = url;
            }
        }

        // Sanderling: a right click has not looked for the place in the text yet.
        let place = hit_test_result
            .dom_position_for_selection
            .clone()
            .or_else(|| {
                self.window
                    .hit_test_from_point_in_viewport(
                        cx,
                        HitTestFlags::IncludeDomPosition,
                        hit_test_result.point_in_frame,
                    )?
                    .dom_position_for_selection
            });
        let misspelling = place.and_then(|place| document.spelling().misspelling_at(&place));
        info.misspelled = misspelling.as_ref().map(|(_, _, word)| word.clone());

        let can_cut = has_selection && editing_context.cutting_enabled();
        let can_copy = has_selection && editing_context.copying_enabled();
        let can_paste = editing_context.pasting_enabled();
        if can_paste {
            info.flags
                .insert(ContextMenuElementInformationFlags::EditableText);
        }
        items.extend(vec![
            ContextMenuItem::Item {
                label: "Cut".into(),
                action: ContextMenuAction::Cut,
                enabled: can_cut,
            },
            ContextMenuItem::Item {
                label: "Copy".into(),
                action: ContextMenuAction::Copy,
                enabled: can_copy,
            },
            ContextMenuItem::Item {
                label: "Paste".into(),
                action: ContextMenuAction::Paste,
                enabled: can_paste,
            },
            ContextMenuItem::Item {
                label: "Select All".into(),
                action: ContextMenuAction::SelectAll,
                enabled: editing_context.has_selectable_text(),
            },
            ContextMenuItem::Separator,
        ]);

        items.extend(vec![
            ContextMenuItem::Item {
                label: "Back".into(),
                action: ContextMenuAction::GoBack,
                enabled: true,
            },
            ContextMenuItem::Item {
                label: "Forward".into(),
                action: ContextMenuAction::GoForward,
                enabled: true,
            },
            ContextMenuItem::Item {
                label: "Reload".into(),
                action: ContextMenuAction::Reload,
                enabled: true,
            },
        ]);

        self.show_embedder_control(
            cx,
            ControlElement::ContextMenu(ContextMenuNodes {
                node: hit_test_result.node.as_traced(),
                anchor_element: anchor_element.map(|element| element.as_traced()),
                image_element: image_element.map(|element| element.as_traced()),
                misspelling: misspelling
                    .map(|(text, place, word)| Misspelling::new(&text, place, word)),
                video_element: video_element.map(|element| element.as_traced()),
            }),
            EmbedderControlRequest::ContextMenu(ContextMenuRequest {
                element_info: info,
                items,
            }),
            Some(hit_test_result.point_in_frame.map(Au::from_f32_px)),
        );
    }

    /// Sanderling: the picture or video that the user sees at a point, although something else is
    /// over it that lets it through.
    fn media_below(&self, cx: &mut JSContext, hit_test_result: &HitTestResult) -> Option<Below> {
        let is_text_field = hit_test_result
            .node
            .inclusive_ancestors(ShadowIncluding::Yes)
            .any(|node| {
                node.is::<HTMLInputElement>() ||
                    node.is::<HTMLTextAreaElement>() ||
                    node.is_editing_host()
            });
        if is_text_field {
            return None;
        }
        for node in self
            .window
            .nodes_at_point(cx, hit_test_result.point_in_frame)
        {
            // Text is on its element, which comes later. Only that one can hide something.
            let Some(element) = node.downcast::<Element>() else {
                continue;
            };
            if let Some(image) = element.downcast::<HTMLImageElement>() {
                if is_spacer(image) {
                    continue;
                }
                return Some(Below::Image(DomRoot::from_ref(image)));
            }
            // What a video consists of is in its shadow tree.
            let media = node
                .inclusive_ancestors(ShadowIncluding::Yes)
                .find_map(DomRoot::downcast::<HTMLMediaElement>);
            if let Some(media) = media {
                return Some(Below::Media(media));
            }
            // These are about the page, not about something on it.
            if element.is::<HTMLHtmlElement>() || element.is::<HTMLBodyElement>() {
                return None;
            }
            let Some(style) = element.style(cx) else {
                continue;
            };
            if style.get_effects().opacity == 0. {
                continue;
            }
            let background = style.get_background();
            if let Some(url) = background.background_image.0.iter().find_map(address) {
                return Some(Below::Background(url));
            }
            let color = style.resolve_color(&background.background_color);
            if color.alpha >= 1. {
                return None;
            }
        }
        None
    }

    pub(crate) fn hide_tooltip(&self) {
        self.visible_elements
            .borrow_mut()
            .retain(|index, control_element| {
                if matches!(control_element, ControlElement::Tooltip(..)) {
                    let id = EmbedderControlId {
                        webview_id: self.window.webview_id(),
                        pipeline_id: self.window.pipeline_id(),
                        index: index.0,
                    };
                    self.window
                        .send_to_embedder(EmbedderMsg::HideEmbedderControl(id));
                    false
                } else {
                    true
                }
            })
    }

    pub(crate) fn show_tooltip(
        &self,
        cx: &mut JSContext,
        text: String,
        element: &HTMLElement,
        point_in_frame: Point2D<f32, CSSPixel>,
    ) {
        self.hide_tooltip();

        self.show_embedder_control(
            cx,
            ControlElement::Tooltip(Dom::from_ref(element)),
            EmbedderControlRequest::Tooltip(TooltipRequest { text }),
            Some(point_in_frame.map(Au::from_f32_px)),
        );
    }
}

/// Sanderling: what is below the place of a click.
enum Below {
    Image(DomRoot<HTMLImageElement>),
    Media(DomRoot<HTMLMediaElement>),
    Background(ServoUrl),
}

/// Sanderling: whether a picture has a single pixel. Some sites put these over the real ones, so that
/// nobody saves those.
fn is_spacer(image: &HTMLImageElement) -> bool {
    image.NaturalWidth() == 1 && image.NaturalHeight() == 1
}

/// Sanderling: the address of a picture in CSS.
fn address(image: &Image) -> Option<ServoUrl> {
    match image {
        Image::Url(url) => Some(url.url()?.clone().into()),
        Image::ImageSet(set) => address(&set.items.get(set.selected_index)?.image),
        _ => None,
    }
}

#[derive(JSTraceable, MallocSizeOf)]
#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
pub(crate) struct ContextMenuNodes {
    /// The node that this menu was triggered on.
    node: Dom<Node>,
    /// The first inclusive ancestor of this node that is an `<a>` if one exists.
    anchor_element: Option<Dom<HTMLAnchorElement>>,
    /// The first inclusive ancestor of this node that is an `<img>` if one exists.
    image_element: Option<Dom<HTMLImageElement>>,
    /// Sanderling: the misspelled word that the user has clicked on.
    misspelling: Option<Misspelling>,
    /// Sanderling: the video that can play in a small window.
    video_element: Option<Dom<HTMLVideoElement>>,
}

impl ContextMenuNodes {
    fn handle_context_menu_action(&self, action: Option<ContextMenuAction>, cx: &mut JSContext) {
        let Some(action) = action else {
            return;
        };

        let window = self.node.owner_window();
        let document = window.Document();
        let set_clipboard_text = |string: String| {
            if string.is_empty() {
                return;
            }
            window.send_to_embedder(EmbedderMsg::SetClipboardText(window.webview_id(), string));
        };

        match action {
            ContextMenuAction::GoBack => {
                let _ = window.History(cx).Back();
            },
            ContextMenuAction::SmallWindow => match &self.video_element {
                Some(video) if video.is_in_small_window() => video.leave_small_window(None),
                Some(video) => {
                    video.open_small_window(cx);
                },
                None => {},
            },
            ContextMenuAction::GoForward => {
                let _ = window.History(cx).Forward();
            },
            ContextMenuAction::Reload => {
                window.Location(cx).reload_without_origin_check(cx, &window);
            },
            ContextMenuAction::CopyLink => {
                let Some(anchor_element) = &self.anchor_element else {
                    return;
                };

                let url_string = anchor_element
                    .full_href_url_for_user_interface()
                    .as_ref()
                    .map(ServoUrl::to_string)
                    .unwrap_or_else(|| String::from(anchor_element.Href(cx.no_gc())));
                set_clipboard_text(url_string);
            },
            ContextMenuAction::OpenLinkInNewWebView => {
                let Some(anchor_element) = &self.anchor_element else {
                    return;
                };
                if let Some(url) = anchor_element.full_href_url_for_user_interface() {
                    document.event_handler().open_url_in_new_webview(cx, url);
                };
            },
            ContextMenuAction::CopyImageLink => {
                let Some(image_element) = &self.image_element else {
                    return;
                };
                let url_string = image_element
                    .full_image_url_for_user_interface()
                    .as_ref()
                    .map(ServoUrl::to_string)
                    .unwrap_or_else(|| String::from(image_element.CurrentSrc()));
                set_clipboard_text(url_string);
            },
            ContextMenuAction::OpenImageInNewView => {
                let Some(image_element) = &self.image_element else {
                    return;
                };
                if let Some(url) = image_element.full_image_url_for_user_interface() {
                    document.event_handler().open_url_in_new_webview(cx, url);
                }
            },
            ContextMenuAction::Cut => {
                let editing_context = document.editing_context(cx.no_gc(), &self.node);
                document.handle_clipboard_action(cx, &editing_context, ClipboardAction::Cut);
            },
            ContextMenuAction::Copy => {
                let editing_context = document.editing_context(cx.no_gc(), &self.node);
                document.handle_clipboard_action(cx, &editing_context, ClipboardAction::Copy);
            },
            ContextMenuAction::Paste => {
                let editing_context = document.editing_context(cx.no_gc(), &self.node);
                document.handle_clipboard_action(cx, &editing_context, ClipboardAction::Paste);
            },
            ContextMenuAction::SelectAll => {
                let editing_context = document.editing_context(cx.no_gc(), &self.node);
                editing_context.select_all(cx);
            },
        }
    }
}
