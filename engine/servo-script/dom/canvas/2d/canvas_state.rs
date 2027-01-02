/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

#![cfg_attr(crown, allow(crown::jscontext_first_arg))]

use std::cell::Cell;
use std::collections::VecDeque;
use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

use app_units::Au;
use cssparser::Parser;
use cssparser::color::clamp_unit_f32;
use euclid::default::{Point2D, Rect, Size2D, Transform2D};
use euclid::{Vector2D, vec2};
use fonts::{
    FontBaseline, FontContext, FontGroup, FontIdentifier, FontRef, ShapingFlags,
    ShapingOptions,
};
use icu_locale_core::LanguageIdentifier;
use js::context::{JSContext, NoGC};
use net_traits::image_cache::{Image, ImageCache, ImageResponse};
use net_traits::request::CorsSettings;
use pixels::Snapshot;
use script_bindings::cell::DomRefCell;
use servo_arc::Arc as ServoArc;
use servo_base::generic_channel::GenericBufferedSender;
use servo_base::{Epoch, generic_channel};
use servo_canvas_traits::canvas::{
    CanvasCommand, CanvasFont, CanvasId, CanvasMsg, CompositionOptions, CompositionOrBlending,
    ConicGradientStyle,
    FillOrStrokeStyle, FillRule, GlyphAndPosition, LineCapStyle, LineJoinStyle, LineOptions,
    LinearGradientStyle, Path, RadialGradientStyle, RangeError, RepetitionStyle, RoundRectRadius,
    CanvasFilter, ShadowOptions, TextRun,
};
use servo_config::pref;
use servo_constellation_traits::ScriptToConstellationMessage;
use servo_url::{ImmutableOrigin, ServoUrl};
use style::color::{AbsoluteColor, ColorFlags, ColorSpace};
use style::computed_values::font_variant_position::T as FontVariantPosition;
use style::context::QuirksMode;
use style::properties::longhands::filter;
use style::properties::longhands::font_variant_caps::computed_value::T as FontVariantCaps;
use style::properties::shorthands::font;
use style::properties::style_structs::Font;
use style::stylesheets::CssRuleType;
use style::values::computed::color::Color as ComputedColor;
use style::values::computed::font::{FontStyle, GenericFontFamily};
use style::values::computed::{
    CSSPixelLength, Filter, FontFeatureSettings, FontVariantEastAsian, FontVariantLigatures,
    FontVariantNumeric, NonNegativeLength, font as computed_font,
};
use style::values::specified::color::Color;
use style::values::specified::font::{self as specified_font, KeywordInfo};
use style::values::specified::{LengthPercentage, LengthUnit};
use style::{Atom, Zero};
use style_traits::values::ToCss;
use style_traits::{CssWriter, ParsingMode};
use unicode_bidi::{BidiInfo, Level};
use unicode_script::Script;
use webrender_api::ImageKey;

use crate::canvas_context::{CanvasContext, OffscreenRenderingContext, RenderingContext};
use crate::conversions::Convert;
use crate::css::css::{ANONYMOUS_CONTENT_URL_DATA, parser_context_for_anonymous_content};
use crate::dom::bindings::codegen::Bindings::CanvasRenderingContext2DBinding::{
    CanvasDirection, CanvasFillRule, CanvasFontKerning, CanvasImageSource, CanvasLineCap, CanvasLineJoin,
    CanvasFontStretch, CanvasFontVariantCaps, CanvasTextAlign, CanvasTextBaseline,
    CanvasTextRendering, ImageDataMethods, ImageSmoothingQuality, PredefinedColorSpace,
};
use crate::dom::bindings::codegen::Bindings::DOMMatrixBinding::DOMMatrix2DInit;
use crate::dom::bindings::codegen::UnionTypes::{
    StringOrCanvasGradientOrCanvasPattern, UnrestrictedDoubleOrDOMPointInit,
    UnrestrictedDoubleOrDOMPointInitOrUnrestrictedDoubleOrDOMPointInitSequence,
};
use crate::dom::bindings::error::{Error, ErrorResult, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::root::{Dom, DomRoot};
use crate::dom::bindings::str::DOMString;
use crate::dom::canvasgradient::{CanvasGradient, CanvasGradientStyle, ToFillOrStrokeStyle};
use crate::dom::canvaspattern::CanvasPattern;
use crate::dom::dommatrix::DOMMatrix;
use crate::dom::dommatrixreadonly::dommatrix2dinit_to_matrix;
use crate::dom::element::Element;
use crate::dom::globalscope::GlobalScope;
use crate::dom::html::htmlcanvaselement::HTMLCanvasElement;
use crate::dom::html::htmlimageelement::{HTMLImageElement, concrete_vector_size};
use crate::dom::html::htmlvideoelement::HTMLVideoElement;
use crate::dom::imagebitmap::ImageBitmap;
use crate::dom::imagedata::ImageData;
use crate::dom::node::{Node, NodeTraits};
use crate::dom::offscreencanvas::OffscreenCanvas;
use crate::dom::paintworkletglobalscope::PaintWorkletGlobalScope;
use crate::dom::textmetrics::TextMetrics;

const HANGING_BASELINE_DEFAULT: f64 = 0.8;
const IDEOGRAPHIC_BASELINE_DEFAULT: f64 = 0.5;

#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
#[derive(Clone, JSTraceable, MallocSizeOf)]
pub(super) enum CanvasFillOrStrokeStyle {
    Color(#[no_trace] AbsoluteColor),
    Gradient(Dom<CanvasGradient>),
    Pattern(Dom<CanvasPattern>),
}

impl CanvasFillOrStrokeStyle {
    fn to_fill_or_stroke_style(&self) -> FillOrStrokeStyle {
        match self {
            CanvasFillOrStrokeStyle::Color(rgba) => FillOrStrokeStyle::Color(*rgba),
            CanvasFillOrStrokeStyle::Gradient(gradient) => gradient.to_fill_or_stroke_style(),
            CanvasFillOrStrokeStyle::Pattern(pattern) => pattern.to_fill_or_stroke_style(),
        }
    }
}

#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
#[derive(Clone, JSTraceable, MallocSizeOf)]
pub(super) struct CanvasContextState {
    global_alpha: f64,
    #[no_trace]
    global_composition: CompositionOrBlending,
    image_smoothing_enabled: bool,
    /// Only kept for scripts.
    image_smoothing_quality: ImageSmoothingQuality,
    fill_style: CanvasFillOrStrokeStyle,
    stroke_style: CanvasFillOrStrokeStyle,
    line_width: f64,
    #[no_trace]
    line_cap: LineCapStyle,
    #[no_trace]
    line_join: LineJoinStyle,
    miter_limit: f64,
    line_dash: Vec<f64>,
    line_dash_offset: f64,
    #[no_trace]
    transform: Transform2D<f64>,
    shadow_offset_x: f64,
    shadow_offset_y: f64,
    shadow_blur: f64,
    #[no_trace]
    shadow_color: AbsoluteColor,
    /// Added for Sanderling: what `filter` says, as the page wrote it.
    filter: DOMString,
    #[no_trace]
    filters: Vec<CanvasFilter>,
    #[no_trace]
    #[conditional_malloc_size_of]
    font_style: Option<ServoArc<Font>>,
    text_align: CanvasTextAlign,
    text_baseline: CanvasTextBaseline,
    direction: CanvasDirection,
    letter_spacing: TextSpacing,
    word_spacing: TextSpacing,
    font_kerning: CanvasFontKerning,
    font_stretch: CanvasFontStretch,
    font_variant_caps: CanvasFontVariantCaps,
    /// Only kept for scripts.
    text_rendering: CanvasTextRendering,
    lang: DOMString,
    /// The number of clips pushed onto the context while in this state.
    /// When restoring old state, same number of clips will be popped to restore state.
    clips_pushed: usize,
}

impl CanvasContextState {
    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-font>
    const DEFAULT_FONT_SIZE_PX: f32 = 10.0;
    const DEFAULT_FONT_STYLE: &'static str = "10px sans-serif";

    pub(super) fn new() -> CanvasContextState {
        CanvasContextState {
            global_alpha: 1.0,
            global_composition: CompositionOrBlending::default(),
            image_smoothing_enabled: true,
            image_smoothing_quality: ImageSmoothingQuality::Low,
            fill_style: CanvasFillOrStrokeStyle::Color(AbsoluteColor::BLACK),
            stroke_style: CanvasFillOrStrokeStyle::Color(AbsoluteColor::BLACK),
            line_width: 1.0,
            line_cap: LineCapStyle::Butt,
            line_join: LineJoinStyle::Miter,
            miter_limit: 10.0,
            transform: Transform2D::identity(),
            shadow_offset_x: 0.0,
            shadow_offset_y: 0.0,
            shadow_blur: 0.0,
            shadow_color: AbsoluteColor::TRANSPARENT_BLACK,
            filter: "none".into(),
            filters: Vec::new(),
            font_style: None,
            text_align: CanvasTextAlign::Start,
            text_baseline: CanvasTextBaseline::Alphabetic,
            direction: CanvasDirection::Inherit,
            letter_spacing: Default::default(),
            word_spacing: Default::default(),
            font_kerning: CanvasFontKerning::Auto,
            font_stretch: CanvasFontStretch::Normal,
            font_variant_caps: CanvasFontVariantCaps::Normal,
            text_rendering: CanvasTextRendering::Auto,
            lang: "inherit".into(),
            line_dash: Vec::new(),
            line_dash_offset: 0.0,
            clips_pushed: 0,
        }
    }

    fn composition_options(&self) -> CompositionOptions {
        CompositionOptions {
            alpha: self.global_alpha,
            composition_operation: self.global_composition,
        }
    }

    fn shadow_options(&self) -> ShadowOptions {
        ShadowOptions {
            offset_x: self.shadow_offset_x,
            offset_y: self.shadow_offset_y,
            blur: self.shadow_blur,
            color: self.shadow_color,
            filters: self.filters.clone(),
        }
    }

    fn line_options(&self) -> LineOptions {
        LineOptions {
            width: self.line_width,
            cap_style: self.line_cap,
            join_style: self.line_join,
            miter_limit: self.miter_limit,
            dash: self.line_dash.iter().map(|x| *x as f32).collect(),
            dash_offset: self.line_dash_offset,
        }
    }
}

/// Added for Sanderling: what `letterSpacing` or `wordSpacing` says.
#[derive(Clone, Copy, Debug, Default, JSTraceable, MallocSizeOf, PartialEq)]
struct TextSpacing {
    number: f32,
    unit: SpacingUnit,
}

/// The units that a page can use without a style around it.
#[derive(Clone, Copy, Debug, Default, JSTraceable, MallocSizeOf, PartialEq)]
enum SpacingUnit {
    #[default]
    Px,
    Pt,
    Em,
    Rem,
}

impl TextSpacing {
    const UNITS: [(&'static str, SpacingUnit); 4] = [
        ("px", SpacingUnit::Px),
        ("pt", SpacingUnit::Pt),
        ("rem", SpacingUnit::Rem),
        ("em", SpacingUnit::Em),
    ];

    fn parse(text: &str) -> Option<TextSpacing> {
        let text = text
            .trim_matches(|c: char| c.is_ascii_whitespace())
            .to_ascii_lowercase();
        let (number, unit) = Self::UNITS
            .iter()
            .find_map(|(name, unit)| Some((text.strip_suffix(name)?, *unit)))
            .or((text.trim_start_matches(['+', '-']) == "0").then_some(("0", SpacingUnit::Px)))?;
        // Rust would also take words such as `inf`.
        if !number.ends_with(|c: char| c.is_ascii_digit()) {
            return None;
        }
        let number = number.parse::<f32>().ok().filter(|n| n.is_finite())?;
        Some(TextSpacing { number, unit })
    }

    fn write(&self) -> String {
        let unit = Self::UNITS.iter().find(|(_, unit)| *unit == self.unit);
        format!("{}{}", self.number, unit.map_or("px", |(name, _)| name))
    }

    fn to_au(self, font_size: Au) -> Au {
        Au::from_f32_px(match self.unit {
            SpacingUnit::Px => self.number,
            SpacingUnit::Pt => self.number * 96. / 72.,
            SpacingUnit::Em => self.number * font_size.to_f32_px(),
            SpacingUnit::Rem => self.number * 16.,
        })
    }
}

/// What a canvas says about the distances in its text.
#[derive(Clone, Copy)]
struct TextSpacings {
    letters: Au,
    words: Au,
    has_kerning: bool,
}

#[cfg_attr(crown, crown::unrooted_must_root_lint::must_root)]
#[derive(JSTraceable, MallocSizeOf)]
pub(super) struct CanvasState {
    #[no_trace]
    canvas_id: CanvasId,
    #[no_trace]
    size: Cell<Size2D<u64>>,
    state: DomRefCell<CanvasContextState>,
    origin_clean: Cell<bool>,
    /// Added for Sanderling: a context without alpha, whose bitmap is black to begin with.
    is_opaque: Cell<bool>,
    #[ignore_malloc_size_of = "ImageCache"]
    #[no_trace]
    image_cache: Arc<dyn ImageCache>,
    /// The base URL for resolving CSS image URL values.
    /// Needed because of <https://github.com/servo/servo/issues/17625>
    #[no_trace]
    base_url: ServoUrl,
    #[no_trace]
    origin: ImmutableOrigin,
    /// Any missing image URLs.
    #[no_trace]
    missing_image_urls: DomRefCell<Vec<ServoUrl>>,
    saved_states: DomRefCell<Vec<CanvasContextState>>,
    /// <https://html.spec.whatwg.org/multipage/#current-default-path>
    #[no_trace]
    current_default_path: DomRefCell<Path>,
    /// Sanderling: the colors that were set last, see [`Self::parse_color`].
    #[no_trace]
    known_colors: DomRefCell<VecDeque<(String, AbsoluteColor)>>,
    /// Buffered sender for batching canvas commands.
    #[no_trace]
    pub(super) buffered_sender: GenericBufferedSender<CanvasMsg, CanvasCommand>,
}

/// Part of step 5 of <https://html.spec.whatwg.org/multipage/#dom-context-2d-roundrect>
/// Validation is done later as order of operations matter.
pub(super) fn round_rect_radii(
    radii: &UnrestrictedDoubleOrDOMPointInitOrUnrestrictedDoubleOrDOMPointInitSequence,
) -> Vec<RoundRectRadius> {
    fn from_inner(radius: &UnrestrictedDoubleOrDOMPointInit) -> RoundRectRadius {
        match radius {
            UnrestrictedDoubleOrDOMPointInit::UnrestrictedDouble(radius) => RoundRectRadius {
                x: *radius,
                y: *radius,
            },
            UnrestrictedDoubleOrDOMPointInit::DOMPointInit(point) => RoundRectRadius {
                x: point.x,
                y: point.y,
            },
        }
    }

    match radii {
        UnrestrictedDoubleOrDOMPointInitOrUnrestrictedDoubleOrDOMPointInitSequence::UnrestrictedDouble(radius) => {
            vec![RoundRectRadius {
                x: *radius,
                y: *radius,
            }]
        },
        UnrestrictedDoubleOrDOMPointInitOrUnrestrictedDoubleOrDOMPointInitSequence::DOMPointInit(point) => {
            vec![RoundRectRadius {
                x: point.x,
                y: point.y,
            }]
        },
        UnrestrictedDoubleOrDOMPointInitOrUnrestrictedDoubleOrDOMPointInitSequence::UnrestrictedDoubleOrDOMPointInitSequence(radii) => {
            radii.iter().map(from_inner).collect()
        },
    }
}

/// Converts a [`RangeError`] from `Path::round_rect` into a DOM `Error`.
pub(super) fn round_rect_error(error: RangeError) -> Error {
    match error {
        RangeError::InvalidSize => {
            Error::Range(c"radii must be a list of size one, two, three, or four".to_owned())
        },
        RangeError::NegativeRadius => Error::Range(c"radii must not be negative".to_owned()),
    }
}

impl CanvasState {
    pub(super) fn new(global: &GlobalScope, size: Size2D<u64>) -> Option<CanvasState> {
        debug!("Creating new canvas rendering context.");
        let (sender, receiver) =
            profile_traits::generic_channel::channel(global.time_profiler_chan().clone()).unwrap();
        let script_to_constellation_chan = global.script_to_constellation_chan();
        debug!("Asking constellation to create new canvas thread.");
        let size = adjust_canvas_size(size);
        script_to_constellation_chan
            .send(ScriptToConstellationMessage::CreateCanvasPaintThread(
                size, sender,
            ))
            .unwrap();
        let (canvas_thread_sender, canvas_id) = receiver.recv().ok()??;
        debug!("Done.");
        // Worklets always receive a unique origin. This messes with fetching
        // cached images in the case of paint worklets, since the image cache
        // is keyed on the origin requesting the image data.
        let origin = if global.is::<PaintWorkletGlobalScope>() {
            global.api_base_url().origin()
        } else {
            global.origin().immutable().clone()
        };
        Some(CanvasState {
            canvas_id,
            size: Cell::new(size),
            state: DomRefCell::new(CanvasContextState::new()),
            origin_clean: Cell::new(true),
            is_opaque: Cell::new(false),
            image_cache: global.image_cache(),
            base_url: global.api_base_url(),
            missing_image_urls: DomRefCell::new(Vec::new()),
            saved_states: DomRefCell::new(Vec::new()),
            origin,
            current_default_path: DomRefCell::new(Path::new()),
            known_colors: Default::default(),
            buffered_sender: GenericBufferedSender::new(
                canvas_thread_sender,
                Box::new(move |cmds| (canvas_id, CanvasCommand::ProcessBatchMessages(cmds))),
                servo_config::pref!(dom_canvas_msg_buffer_size) as usize,
            ),
        })
    }

    pub(super) fn make_opaque(&self) {
        self.is_opaque.set(true);
        self.blacken(self.size.get().to_f32().into(), Transform2D::identity());
    }

    /// Paints what was just cleared black if this canvas is opaque.
    fn blacken(&self, rect: Rect<f32>, transform: Transform2D<f64>) {
        if !self.is_opaque.get() {
            return;
        }
        let state = CanvasContextState::new();
        self.send_canvas_command(CanvasCommand::FillRect(
            rect,
            FillOrStrokeStyle::Color(AbsoluteColor::BLACK),
            state.shadow_options(),
            state.composition_options(),
            transform,
        ));
    }

    pub(super) fn set_image_key(&self, image_key: ImageKey) {
        // Sanderling: also while the canvas is empty. It can be given a size later, and the page then
        // waits for a picture that never comes if its key was not told.
        // Flushing is not required for correctness, but optimization heuristics for heavy command.
        self.buffered_sender
            .send_immediate(CanvasCommand::SetImageKey(image_key))
            .unwrap();
    }

    pub(super) fn get_missing_image_urls(&self) -> &DomRefCell<Vec<ServoUrl>> {
        &self.missing_image_urls
    }

    pub(super) fn get_canvas_id(&self) -> CanvasId {
        self.canvas_id
    }

    pub(super) fn bitmap_dimensions(&self) -> Size2D<u64> {
        self.size.get()
    }

    pub(super) fn is_paintable(&self) -> bool {
        !self.size.get().is_empty()
    }

    pub(super) fn send_canvas_command(&self, msg: CanvasCommand) {
        if !self.is_paintable() {
            return;
        }
        self.buffered_sender.send(msg).unwrap();
    }

    /// Send a canvas command immediately.
    /// If there are buffered commands, they are combined with this message
    /// into a single `ProcessBatchMessages` to preserve ordering and avoid
    /// two separate sends.
    pub(super) fn send_canvas_command_immediate(&self, msg: CanvasCommand) {
        if !self.is_paintable() {
            self.buffered_sender.flush().unwrap();
        } else {
            self.buffered_sender.send_immediate(msg).unwrap();
        }
    }

    /// Updates WR image and blocks on completion
    pub(super) fn update_rendering(&self, canvas_epoch: Option<Epoch>) -> bool {
        if !self.is_paintable() {
            return false;
        }

        self.send_canvas_command_immediate(CanvasCommand::UpdateImage(canvas_epoch));
        true
    }

    /// <https://html.spec.whatwg.org/multipage/#concept-canvas-set-bitmap-dimensions>
    pub(super) fn set_bitmap_dimensions(&self, size: Size2D<u64>) {
        // Step 1. Reset the rendering context to its default state.
        self.reset_to_initial_state();

        // Step 2. Resize the output bitmap to the new width and height.
        self.size.replace(adjust_canvas_size(size));
        // Discard buffered commands targeting the old canvas.
        self.buffered_sender.discard();
        // Flushing is not required for correctness, but optimization heuristics for heavy command.
        self.send_canvas_command_immediate(CanvasCommand::Recreate(Some(self.size.get())));
        self.blacken(self.size.get().to_f32().into(), Transform2D::identity());
    }

    /// <https://html.spec.whatwg.org/multipage/#reset-the-rendering-context-to-its-default-state>
    pub(super) fn reset(&self) {
        self.reset_to_initial_state();

        if !self.is_paintable() {
            return;
        }

        // Step 1. Clear canvas's bitmap to transparent black.
        // Discard buffered commands targeting the old canvas.
        self.buffered_sender.discard();
        // Flushing is not required for correctness, but optimization heuristics for heavy command.
        self.send_canvas_command_immediate(CanvasCommand::Recreate(None));
        self.blacken(self.size.get().to_f32().into(), Transform2D::identity());
    }

    /// <https://html.spec.whatwg.org/multipage/#reset-the-rendering-context-to-its-default-state>
    fn reset_to_initial_state(&self) {
        // Step 2. Empty the list of subpaths in context's current default path.
        *self.current_default_path.borrow_mut() = Path::new();

        // Step 3. Clear the context's drawing state stack.
        self.saved_states.borrow_mut().clear();

        // Step 4. Reset everything that drawing state consists of to their initial values.
        *self.state.borrow_mut() = CanvasContextState::new();

        // <https://html.spec.whatwg.org/multipage/#security-with-canvas-elements>
        // The flag can be reset in certain situations; for example, when changing the value of the
        // width or the height content attribute of the canvas element to which a
        // CanvasRenderingContext2D is bound, the bitmap is cleared and its origin-clean flag is
        // reset.
        self.set_origin_clean(true);
    }

    pub(super) fn reset_bitmap(&self) {
        if !self.is_paintable() {
            return;
        }

        self.send_canvas_command(CanvasCommand::ClearRect(
            self.size.get().to_f32().into(),
            Transform2D::identity(),
        ));
        self.blacken(self.size.get().to_f32().into(), Transform2D::identity());
    }

    fn create_drawable_rect(&self, x: f64, y: f64, w: f64, h: f64) -> Option<Rect<f32>> {
        if !([x, y, w, h].iter().all(|val| val.is_finite())) {
            return None;
        }

        if w == 0.0 && h == 0.0 {
            return None;
        }

        Some(Rect::new(
            Point2D::new(x as f32, y as f32),
            Size2D::new(w as f32, h as f32),
        ))
    }

    pub(super) fn origin_is_clean(&self) -> bool {
        self.origin_clean.get()
    }

    fn set_origin_clean(&self, origin_clean: bool) {
        self.origin_clean.set(origin_clean);
    }

    /// <https://html.spec.whatwg.org/multipage/#the-image-argument-is-not-origin-clean>
    fn is_origin_clean(&self, source: CanvasImageSource) -> bool {
        match source {
            CanvasImageSource::HTMLImageElement(image) => {
                image.same_origin(&GlobalScope::entry().origin())
            },
            CanvasImageSource::HTMLVideoElement(video) => video.origin_is_clean(),
            CanvasImageSource::HTMLCanvasElement(canvas) => canvas.origin_is_clean(),
            CanvasImageSource::ImageBitmap(bitmap) => bitmap.origin_is_clean(),
            CanvasImageSource::OffscreenCanvas(canvas) => canvas.origin_is_clean(),
            // Sanderling: pages can get a value with the address of any image.
            CanvasImageSource::CSSStyleValue(_) => false,
        }
    }

    fn fetch_image_data(
        &self,
        url: ServoUrl,
        cors_setting: Option<CorsSettings>,
    ) -> Option<Snapshot> {
        let raster_image = match self.request_image_from_cache(url, cors_setting) {
            ImageResponse::Loaded(image, _) => {
                if let Some(image) = image.as_raster_image() {
                    image
                } else {
                    // TODO: https://html.spec.whatwg.org/multipage/#dom-context-2d-drawimage
                    warn!("Vector images are not supported as image source in canvas2d");
                    return None;
                }
            },
            ImageResponse::FailedToLoadOrDecode | ImageResponse::MetadataLoaded(_) => {
                return None;
            },
        };

        Some(raster_image.as_snapshot())
    }

    fn request_image_from_cache(
        &self,
        url: ServoUrl,
        cors_setting: Option<CorsSettings>,
    ) -> ImageResponse {
        match self
            .image_cache
            .get_image(url.clone(), self.origin.clone(), cors_setting)
        {
            Some(image) => ImageResponse::Loaded(image, url),
            None => {
                // Rather annoyingly, we get the same response back from
                // A load which really failed and from a load which hasn't started yet.
                self.missing_image_urls.borrow_mut().push(url);
                ImageResponse::FailedToLoadOrDecode
            },
        }
    }

    ///
    /// drawImage coordinates explained
    ///
    /// ```
    ///  Source Image      Destination Canvas
    /// +-------------+     +-------------+
    /// |             |     |             |
    /// |(sx,sy)      |     |(dx,dy)      |
    /// |   +----+    |     |   +----+    |
    /// |   |    |    |     |   |    |    |
    /// |   |    |sh  |---->|   |    |dh  |
    /// |   |    |    |     |   |    |    |
    /// |   +----+    |     |   +----+    |
    /// |     sw      |     |     dw      |
    /// |             |     |             |
    /// +-------------+     +-------------+
    /// ```
    ///
    /// The rectangle (sx, sy, sw, sh) from the source image
    /// is copied on the rectangle (dx, dy, dh, dw) of the destination canvas
    ///
    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-drawimage>
    #[expect(clippy::too_many_arguments)]
    fn draw_image_internal(
        &self,
        htmlcanvas: Option<&HTMLCanvasElement>,
        image: CanvasImageSource,
        sx: f64,
        sy: f64,
        sw: Option<f64>,
        sh: Option<f64>,
        dx: f64,
        dy: f64,
        dw: Option<f64>,
        dh: Option<f64>,
    ) -> ErrorResult {
        if !self.is_paintable() {
            return Ok(());
        }

        let result = match image {
            CanvasImageSource::HTMLImageElement(ref image) => {
                // https://html.spec.whatwg.org/multipage/#drawing-images
                // 2. Let usability be the result of checking the usability of image.
                // 3. If usability is bad, then return (without drawing anything).
                if !image.is_usable()? {
                    return Ok(());
                }

                self.draw_html_image_element(image, htmlcanvas, sx, sy, sw, sh, dx, dy, dw, dh);
                Ok(())
            },
            CanvasImageSource::HTMLVideoElement(ref video) => {
                // <https://html.spec.whatwg.org/multipage/#check-the-usability-of-the-image-argument>
                // Step 2. Let usability be the result of checking the usability of image.
                // Step 3. If usability is bad, then return (without drawing anything).
                if !video.is_usable() {
                    return Ok(());
                }

                self.draw_html_video_element(video, htmlcanvas, sx, sy, sw, sh, dx, dy, dw, dh);
                Ok(())
            },
            CanvasImageSource::HTMLCanvasElement(ref canvas) => {
                // <https://html.spec.whatwg.org/multipage/#check-the-usability-of-the-image-argument>
                if canvas.get_size().is_empty() {
                    return Err(Error::InvalidState(None));
                }

                self.draw_html_canvas_element(canvas, htmlcanvas, sx, sy, sw, sh, dx, dy, dw, dh)
            },
            CanvasImageSource::ImageBitmap(ref bitmap) => {
                // <https://html.spec.whatwg.org/multipage/#check-the-usability-of-the-image-argument>
                if bitmap.is_detached() {
                    return Err(Error::InvalidState(None));
                }

                self.draw_image_bitmap(bitmap, htmlcanvas, sx, sy, sw, sh, dx, dy, dw, dh);
                Ok(())
            },
            CanvasImageSource::OffscreenCanvas(ref canvas) => {
                // <https://html.spec.whatwg.org/multipage/#check-the-usability-of-the-image-argument>
                if canvas.get_size().is_empty() {
                    return Err(Error::InvalidState(None));
                }

                self.draw_offscreen_canvas(canvas, htmlcanvas, sx, sy, sw, sh, dx, dy, dw, dh)
            },
            CanvasImageSource::CSSStyleValue(ref value) => {
                let url = value
                    .get_url(self.base_url.clone())
                    .ok_or(Error::InvalidState(None))?;
                self.fetch_and_draw_image_data(
                    htmlcanvas, url, None, sx, sy, sw, sh, dx, dy, dw, dh,
                )
            },
        };

        if result.is_ok() && !self.is_origin_clean(image) {
            self.set_origin_clean(false);
        }
        result
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-drawimage>
    #[expect(clippy::too_many_arguments)]
    fn draw_html_image_element(
        &self,
        image: &HTMLImageElement,
        canvas: Option<&HTMLCanvasElement>,
        sx: f64,
        sy: f64,
        sw: Option<f64>,
        sh: Option<f64>,
        dx: f64,
        dy: f64,
        dw: Option<f64>,
        dh: Option<f64>,
    ) {
        let (snapshot, image_size, scale) = match image.image_data() {
            Some(Image::Vector(vector_image)) => {
                // Sanderling: an SVG file is drawn in as many pixels as it covers.
                let size = concrete_vector_size(&vector_image, self.size.get().to_f64());
                let transform = self.state.borrow().transform;
                let ratio = |to: Option<f64>, from: Option<f64>, natural: f64| {
                    to.unwrap_or(natural) / from.unwrap_or(natural)
                };
                let shown = Size2D::new(
                    size.width *
                        ratio(dw, sw, size.width).abs() *
                        transform.m11.hypot(transform.m12),
                    size.height *
                        ratio(dh, sh, size.height).abs() *
                        transform.m21.hypot(transform.m22),
                );
                /// Larger ones are drawn with fewer pixels than they cover.
                const MOST: f64 = 4096.;
                if !(shown.width.is_finite() && shown.height.is_finite()) {
                    return;
                }
                let pixels = Size2D::new(
                    shown.width.ceil().clamp(1., MOST),
                    shown.height.ceil().clamp(1., MOST),
                );
                let Some(snapshot) =
                    image.draw_vector_image(&vector_image, size, pixels.to_u32())
                else {
                    return;
                };
                let scale = (pixels.width / size.width, pixels.height / size.height);
                (snapshot, size, scale)
            },
            _ => {
                let Some(snapshot) = image.get_raster_image_data() else {
                    return;
                };
                let size = snapshot.size().to_f64();
                (snapshot, size, (1., 1.))
            },
        };

        // Step 4. Establish the source and destination rectangles.
        let dw = dw.unwrap_or(image_size.width);
        let dh = dh.unwrap_or(image_size.height);
        let sw = sw.unwrap_or(image_size.width);
        let sh = sh.unwrap_or(image_size.height);

        let (source_rect, dest_rect) = self.adjust_source_dest_rects(
            snapshot.size(),
            sx * scale.0,
            sy * scale.1,
            sw * scale.0,
            sh * scale.1,
            dx,
            dy,
            dw,
            dh,
        );

        // Step 5. If one of the sw or sh arguments is zero, then return. Nothing is painted.
        if !is_rect_valid(source_rect) || !is_rect_valid(dest_rect) {
            return;
        }

        let smoothing_enabled = self.state.borrow().image_smoothing_enabled;

        self.send_canvas_command(CanvasCommand::DrawImage(
            snapshot.into_shared(),
            dest_rect,
            source_rect,
            smoothing_enabled,
            self.state.borrow().shadow_options(),
            self.state.borrow().composition_options(),
            self.state.borrow().transform,
        ));

        self.mark_as_dirty(canvas);
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-drawimage>
    #[expect(clippy::too_many_arguments)]
    fn draw_html_video_element(
        &self,
        video: &HTMLVideoElement,
        canvas: Option<&HTMLCanvasElement>,
        sx: f64,
        sy: f64,
        sw: Option<f64>,
        sh: Option<f64>,
        dx: f64,
        dy: f64,
        dw: Option<f64>,
        dh: Option<f64>,
    ) {
        let Some(snapshot) = video.get_current_frame_data() else {
            return;
        };

        // Step 4. Establish the source and destination rectangles.
        let video_size = snapshot.size();
        let dw = dw.unwrap_or(video_size.width as f64);
        let dh = dh.unwrap_or(video_size.height as f64);
        let sw = sw.unwrap_or(video_size.width as f64);
        let sh = sh.unwrap_or(video_size.height as f64);

        let (source_rect, dest_rect) =
            self.adjust_source_dest_rects(video_size, sx, sy, sw, sh, dx, dy, dw, dh);

        // Step 5. If one of the sw or sh arguments is zero, then return. Nothing is painted.
        if !is_rect_valid(source_rect) || !is_rect_valid(dest_rect) {
            return;
        }

        let smoothing_enabled = self.state.borrow().image_smoothing_enabled;

        self.send_canvas_command(CanvasCommand::DrawImage(
            snapshot.into_shared(),
            dest_rect,
            source_rect,
            smoothing_enabled,
            self.state.borrow().shadow_options(),
            self.state.borrow().composition_options(),
            self.state.borrow().transform,
        ));

        self.mark_as_dirty(canvas);
    }

    #[expect(clippy::too_many_arguments)]
    fn draw_offscreen_canvas(
        &self,
        canvas: &OffscreenCanvas,
        htmlcanvas: Option<&HTMLCanvasElement>,
        sx: f64,
        sy: f64,
        sw: Option<f64>,
        sh: Option<f64>,
        dx: f64,
        dy: f64,
        dw: Option<f64>,
        dh: Option<f64>,
    ) -> ErrorResult {
        let canvas_size = canvas
            .context()
            .map_or_else(|| canvas.get_size(), |context| context.size());

        let dw = dw.unwrap_or(canvas_size.width as f64);
        let dh = dh.unwrap_or(canvas_size.height as f64);
        let sw = sw.unwrap_or(canvas_size.width as f64);
        let sh = sh.unwrap_or(canvas_size.height as f64);

        let image_size = Size2D::new(canvas_size.width, canvas_size.height);
        // 2. Establish the source and destination rectangles
        let (source_rect, dest_rect) =
            self.adjust_source_dest_rects(image_size, sx, sy, sw, sh, dx, dy, dw, dh);

        if !is_rect_valid(source_rect) || !is_rect_valid(dest_rect) {
            return Ok(());
        }

        let smoothing_enabled = self.state.borrow().image_smoothing_enabled;

        if let Some(context) = canvas.context() {
            match *context {
                OffscreenRenderingContext::Context2d(ref context) => {
                    self.buffered_sender.flush().unwrap();
                    context.send_canvas_command_immediate(CanvasCommand::DrawImageInOther(
                        self.get_canvas_id(),
                        dest_rect,
                        source_rect,
                        smoothing_enabled,
                        self.state.borrow().shadow_options(),
                        self.state.borrow().composition_options(),
                        self.state.borrow().transform,
                    ));
                },
                OffscreenRenderingContext::BitmapRenderer(ref context) => {
                    let Some(snapshot) = context.get_image_data() else {
                        return Ok(());
                    };

                    self.send_canvas_command(CanvasCommand::DrawImage(
                        snapshot.into_shared(),
                        dest_rect,
                        source_rect,
                        smoothing_enabled,
                        self.state.borrow().shadow_options(),
                        self.state.borrow().composition_options(),
                        self.state.borrow().transform,
                    ));
                },
                #[cfg(feature = "webgl")]
                OffscreenRenderingContext::WebGL(ref context) => {
                    let Some(snapshot) = context.get_image_data() else {
                        return Ok(());
                    };

                    self.send_canvas_command(CanvasCommand::DrawImage(
                        snapshot.into_shared(),
                        dest_rect,
                        source_rect,
                        smoothing_enabled,
                        self.state.borrow().shadow_options(),
                        self.state.borrow().composition_options(),
                        self.state.borrow().transform,
                    ));
                },
                #[cfg(feature = "webgl")]
                OffscreenRenderingContext::WebGL2(ref context) => {
                    let Some(snapshot) = context.get_image_data() else {
                        return Ok(());
                    };

                    self.send_canvas_command(CanvasCommand::DrawImage(
                        snapshot.into_shared(),
                        dest_rect,
                        source_rect,
                        smoothing_enabled,
                        self.state.borrow().shadow_options(),
                        self.state.borrow().composition_options(),
                        self.state.borrow().transform,
                    ));
                },
                #[cfg(feature = "webgpu")]
                OffscreenRenderingContext::WebGPU(ref context) => {
                    let Some(snapshot) = context.get_image_data() else {
                        return Ok(());
                    };

                    self.send_canvas_command(CanvasCommand::DrawImage(
                        snapshot.into_shared(),
                        dest_rect,
                        source_rect,
                        smoothing_enabled,
                        self.state.borrow().shadow_options(),
                        self.state.borrow().composition_options(),
                        self.state.borrow().transform,
                    ));
                },
                OffscreenRenderingContext::Detached => return Err(Error::InvalidState(None)),
            }
        } else {
            self.send_canvas_command(CanvasCommand::DrawEmptyImage(
                image_size,
                dest_rect,
                source_rect,
                self.state.borrow().shadow_options(),
                self.state.borrow().composition_options(),
                self.state.borrow().transform,
            ));
        }

        self.mark_as_dirty(htmlcanvas);
        Ok(())
    }

    #[expect(clippy::too_many_arguments)]
    fn draw_html_canvas_element(
        &self,
        canvas: &HTMLCanvasElement,             // source canvas
        htmlcanvas: Option<&HTMLCanvasElement>, // destination canvas
        sx: f64,
        sy: f64,
        sw: Option<f64>,
        sh: Option<f64>,
        dx: f64,
        dy: f64,
        dw: Option<f64>,
        dh: Option<f64>,
    ) -> ErrorResult {
        let canvas_size = canvas
            .context()
            .map_or_else(|| canvas.get_size(), |context| context.size());

        let dw = dw.unwrap_or(canvas_size.width as f64);
        let dh = dh.unwrap_or(canvas_size.height as f64);
        let sw = sw.unwrap_or(canvas_size.width as f64);
        let sh = sh.unwrap_or(canvas_size.height as f64);

        let image_size = Size2D::new(canvas_size.width, canvas_size.height);
        // 2. Establish the source and destination rectangles
        let (source_rect, dest_rect) =
            self.adjust_source_dest_rects(image_size, sx, sy, sw, sh, dx, dy, dw, dh);

        if !is_rect_valid(source_rect) || !is_rect_valid(dest_rect) {
            return Ok(());
        }

        let smoothing_enabled = self.state.borrow().image_smoothing_enabled;

        if let Some(context) = canvas.context() {
            match *context {
                RenderingContext::Context2d(ref context) => {
                    self.buffered_sender.flush().unwrap();
                    context.send_canvas_command_immediate(CanvasCommand::DrawImageInOther(
                        self.get_canvas_id(),
                        dest_rect,
                        source_rect,
                        smoothing_enabled,
                        self.state.borrow().shadow_options(),
                        self.state.borrow().composition_options(),
                        self.state.borrow().transform,
                    ));
                },
                RenderingContext::Placeholder(ref context) => {
                    // Nothing was drawn yet.
                    let Some(context) = context.context() else {
                        return Ok(());
                    };
                    match *context {
                        OffscreenRenderingContext::Context2d(ref context) => {
                            self.buffered_sender.flush().unwrap();
                            context.send_canvas_command_immediate(CanvasCommand::DrawImageInOther(
                                self.get_canvas_id(),
                                dest_rect,
                                source_rect,
                                smoothing_enabled,
                                self.state.borrow().shadow_options(),
                                self.state.borrow().composition_options(),
                                self.state.borrow().transform,
                            ));
                        },
                        OffscreenRenderingContext::BitmapRenderer(ref context) => {
                            let Some(snapshot) = context.get_image_data() else {
                                return Ok(());
                            };

                            self.send_canvas_command(CanvasCommand::DrawImage(
                                snapshot.into_shared(),
                                dest_rect,
                                source_rect,
                                smoothing_enabled,
                                self.state.borrow().shadow_options(),
                                self.state.borrow().composition_options(),
                                self.state.borrow().transform,
                            ));
                        },
                        #[cfg(feature = "webgl")]
                        OffscreenRenderingContext::WebGL(ref context) => {
                            let Some(snapshot) = context.get_image_data() else {
                                return Ok(());
                            };

                            self.send_canvas_command(CanvasCommand::DrawImage(
                                snapshot.into_shared(),
                                dest_rect,
                                source_rect,
                                smoothing_enabled,
                                self.state.borrow().shadow_options(),
                                self.state.borrow().composition_options(),
                                self.state.borrow().transform,
                            ));
                        },

                        #[cfg(feature = "webgl")]
                        OffscreenRenderingContext::WebGL2(ref context) => {
                            let Some(snapshot) = context.get_image_data() else {
                                return Ok(());
                            };

                            self.send_canvas_command(CanvasCommand::DrawImage(
                                snapshot.into_shared(),
                                dest_rect,
                                source_rect,
                                smoothing_enabled,
                                self.state.borrow().shadow_options(),
                                self.state.borrow().composition_options(),
                                self.state.borrow().transform,
                            ));
                        },
                        #[cfg(feature = "webgpu")]
                        OffscreenRenderingContext::WebGPU(ref context) => {
                            let Some(snapshot) = context.get_image_data() else {
                                return Ok(());
                            };

                            self.send_canvas_command(CanvasCommand::DrawImage(
                                snapshot.into_shared(),
                                dest_rect,
                                source_rect,
                                smoothing_enabled,
                                self.state.borrow().shadow_options(),
                                self.state.borrow().composition_options(),
                                self.state.borrow().transform,
                            ));
                        },
                        // Someone else draws into it. What that is stays unknown here.
                        OffscreenRenderingContext::Detached => return Ok(()),
                    }
                },
                // Sanderling: WebGL as well. Servo threw an error.
                _ => {
                    let Some(snapshot) = canvas.get_image_data() else {
                        return Ok(());
                    };

                    self.send_canvas_command(CanvasCommand::DrawImage(
                        snapshot.into_shared(),
                        dest_rect,
                        source_rect,
                        smoothing_enabled,
                        self.state.borrow().shadow_options(),
                        self.state.borrow().composition_options(),
                        self.state.borrow().transform,
                    ));
                },
            }
        } else {
            self.send_canvas_command(CanvasCommand::DrawEmptyImage(
                image_size,
                dest_rect,
                source_rect,
                self.state.borrow().shadow_options(),
                self.state.borrow().composition_options(),
                self.state.borrow().transform,
            ));
        }

        self.mark_as_dirty(htmlcanvas);
        Ok(())
    }

    #[expect(clippy::too_many_arguments)]
    fn fetch_and_draw_image_data(
        &self,
        canvas: Option<&HTMLCanvasElement>,
        url: ServoUrl,
        cors_setting: Option<CorsSettings>,
        sx: f64,
        sy: f64,
        sw: Option<f64>,
        sh: Option<f64>,
        dx: f64,
        dy: f64,
        dw: Option<f64>,
        dh: Option<f64>,
    ) -> ErrorResult {
        debug!("Fetching image {}.", url);
        let snapshot = self
            .fetch_image_data(url, cors_setting)
            .ok_or(Error::InvalidState(None))?;
        let image_size = snapshot.size();

        let dw = dw.unwrap_or(image_size.width as f64);
        let dh = dh.unwrap_or(image_size.height as f64);
        let sw = sw.unwrap_or(image_size.width as f64);
        let sh = sh.unwrap_or(image_size.height as f64);

        // Establish the source and destination rectangles
        let (source_rect, dest_rect) =
            self.adjust_source_dest_rects(image_size, sx, sy, sw, sh, dx, dy, dw, dh);

        if !is_rect_valid(source_rect) || !is_rect_valid(dest_rect) {
            return Ok(());
        }

        let smoothing_enabled = self.state.borrow().image_smoothing_enabled;
        self.send_canvas_command(CanvasCommand::DrawImage(
            snapshot.into_shared(),
            dest_rect,
            source_rect,
            smoothing_enabled,
            self.state.borrow().shadow_options(),
            self.state.borrow().composition_options(),
            self.state.borrow().transform,
        ));
        self.mark_as_dirty(canvas);
        Ok(())
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-drawimage>
    #[expect(clippy::too_many_arguments)]
    fn draw_image_bitmap(
        &self,
        bitmap: &ImageBitmap,
        canvas: Option<&HTMLCanvasElement>,
        sx: f64,
        sy: f64,
        sw: Option<f64>,
        sh: Option<f64>,
        dx: f64,
        dy: f64,
        dw: Option<f64>,
        dh: Option<f64>,
    ) {
        let Some(snapshot) = bitmap.pixels_for_canvas() else {
            return;
        };

        // Step 4. Establish the source and destination rectangles.
        let bitmap_size = snapshot.size();
        let dw = dw.unwrap_or(bitmap_size.width as f64);
        let dh = dh.unwrap_or(bitmap_size.height as f64);
        let sw = sw.unwrap_or(bitmap_size.width as f64);
        let sh = sh.unwrap_or(bitmap_size.height as f64);

        let (source_rect, dest_rect) =
            self.adjust_source_dest_rects(bitmap_size, sx, sy, sw, sh, dx, dy, dw, dh);

        // Step 5. If one of the sw or sh arguments is zero, then return. Nothing is painted.
        if !is_rect_valid(source_rect) || !is_rect_valid(dest_rect) {
            return;
        }

        let smoothing_enabled = self.state.borrow().image_smoothing_enabled;

        // Sanderling: copies only what is drawn.
        let whole_pixels = source_rect.round_out();
        let (snapshot, source_rect) = if source_rect == whole_pixels {
            let part = snapshot.get_rect(source_rect.to_u32());
            (part, Rect::from_size(source_rect.size))
        } else {
            (snapshot, source_rect)
        };

        self.send_canvas_command(CanvasCommand::DrawImage(
            snapshot.into_shared(),
            dest_rect,
            source_rect,
            smoothing_enabled,
            self.state.borrow().shadow_options(),
            self.state.borrow().composition_options(),
            self.state.borrow().transform,
        ));

        self.mark_as_dirty(canvas);
    }

    pub(super) fn mark_as_dirty(&self, canvas: Option<&HTMLCanvasElement>) {
        if let Some(canvas) = canvas {
            canvas.mark_as_dirty();
        }
    }

    /// It is used by DrawImage to calculate the size of the source and destination rectangles based
    /// on the drawImage call arguments
    /// source rectangle = area of the original image to be copied
    /// destination rectangle = area of the destination canvas where the source image is going to be drawn
    #[expect(clippy::too_many_arguments)]
    fn adjust_source_dest_rects(
        &self,
        image_size: Size2D<u32>,
        sx: f64,
        sy: f64,
        sw: f64,
        sh: f64,
        dx: f64,
        dy: f64,
        dw: f64,
        dh: f64,
    ) -> (Rect<f64>, Rect<f64>) {
        let image_rect = Rect::new(
            Point2D::zero(),
            Size2D::new(image_size.width, image_size.height),
        );

        // The source rectangle is the rectangle whose corners are the four points (sx, sy),
        // (sx+sw, sy), (sx+sw, sy+sh), (sx, sy+sh).
        let source_rect = Rect::new(
            Point2D::new(sx.min(sx + sw), sy.min(sy + sh)),
            Size2D::new(sw.abs(), sh.abs()),
        );

        // When the source rectangle is outside the source image,
        // the source rectangle must be clipped to the source image
        let source_rect_clipped = source_rect
            .intersection(&image_rect.to_f64())
            .unwrap_or(Rect::zero());

        // Width and height ratios between the non clipped and clipped source rectangles
        let width_ratio: f64 = source_rect_clipped.size.width / source_rect.size.width;
        let height_ratio: f64 = source_rect_clipped.size.height / source_rect.size.height;

        // When the source rectangle is outside the source image,
        // the destination rectangle must be clipped in the same proportion.
        // The destination rectangle is the rectangle whose corners are the four points (dx, dy),
        // (dx+dw, dy), (dx+dw, dy+dh), (dx, dy+dh).
        let cut_off = source_rect_clipped.origin - source_rect.origin;
        let dest_rect = Rect::new(
            Point2D::new(
                dx.min(dx + dw) + dw.abs() * (cut_off.x / source_rect.size.width),
                dy.min(dy + dh) + dh.abs() * (cut_off.y / source_rect.size.height),
            ),
            Size2D::new(dw.abs() * width_ratio, dh.abs() * height_ratio),
        );

        let source_rect = Rect::new(
            Point2D::new(source_rect_clipped.origin.x, source_rect_clipped.origin.y),
            Size2D::new(
                source_rect_clipped.size.width,
                source_rect_clipped.size.height,
            ),
        );

        self.visible_part(source_rect, dest_rect)
            .unwrap_or((source_rect, dest_rect))
    }

    /// Added for Sanderling: maps draw a large picture many times larger than the canvas and show a
    /// small part. The same drawing without most of what falls outside of the canvas, or `None` if
    /// that would save little.
    fn visible_part(&self, source: Rect<f64>, dest: Rect<f64>) -> Option<(Rect<f64>, Rect<f64>)> {
        /// Smoothing looks at the pixels around each one.
        const MARGIN: f64 = 4.0;
        const MIN_AREA: f64 = 256.0 * 256.0;

        let state = self.state.borrow();
        let is_simple = state.global_composition == CompositionOrBlending::default() &&
            !state.shadow_options().need_to_draw_shadow() &&
            state.filters.is_empty();
        // The picture is cut between whole pixels, or it would be drawn a little differently.
        if !is_simple || source != source.round_out() || source.area() < MIN_AREA {
            return None;
        }
        let canvas = Rect::from_size(self.size.get().to_f64());
        let visible = state
            .transform
            .inverse()?
            .outer_transformed_rect(&canvas)
            .intersection(&dest)?;
        let (scale_x, scale_y) = (
            dest.size.width / source.size.width,
            dest.size.height / source.size.height,
        );
        let part = visible
            .translate(-dest.origin.to_vector())
            .scale(1.0 / scale_x, 1.0 / scale_y)
            .inflate(MARGIN, MARGIN)
            .translate(source.origin.to_vector())
            .round_out()
            .intersection(&source)?;
        // This is false as well if something is not a number.
        if !(part.area() > 0.0 && part.area() < source.area() / 2.0) {
            return None;
        }
        let dest = part
            .translate(-source.origin.to_vector())
            .scale(scale_x, scale_y)
            .translate(dest.origin.to_vector());
        Some((part, dest))
    }

    fn update_transform(&self, transform: Transform2D<f64>) {
        let mut state = self.state.borrow_mut();
        self.current_default_path
            .borrow_mut()
            .transform(state.transform.cast());
        state.transform = transform;
        if let Some(inverse) = transform.inverse() {
            self.current_default_path
                .borrow_mut()
                .transform(inverse.cast());
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-fillrect>
    pub(super) fn fill_rect(&self, x: f64, y: f64, width: f64, height: f64) {
        if let Some(rect) = self.create_drawable_rect(x, y, width, height) {
            let style = self.state.borrow().fill_style.to_fill_or_stroke_style();
            self.send_canvas_command(CanvasCommand::FillRect(
                rect,
                style,
                self.state.borrow().shadow_options(),
                self.state.borrow().composition_options(),
                self.state.borrow().transform,
            ));
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-clearrect>
    pub(super) fn clear_rect(&self, x: f64, y: f64, width: f64, height: f64) {
        if let Some(rect) = self.create_drawable_rect(x, y, width, height) {
            let transform = self.state.borrow().transform;
            self.send_canvas_command(CanvasCommand::ClearRect(rect, transform));
            self.blacken(rect, transform);
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-strokerect>
    pub(super) fn stroke_rect(&self, x: f64, y: f64, width: f64, height: f64) {
        if let Some(rect) = self.create_drawable_rect(x, y, width, height) {
            let style = self.state.borrow().stroke_style.to_fill_or_stroke_style();
            self.send_canvas_command(CanvasCommand::StrokeRect(
                rect,
                style,
                self.state.borrow().line_options(),
                self.state.borrow().shadow_options(),
                self.state.borrow().composition_options(),
                self.state.borrow().transform,
            ));
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-shadowoffsetx>
    pub(super) fn shadow_offset_x(&self) -> f64 {
        self.state.borrow().shadow_offset_x
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-shadowoffsetx>
    pub(super) fn set_shadow_offset_x(&self, value: f64) {
        if !value.is_finite() || value == self.state.borrow().shadow_offset_x {
            return;
        }
        self.state.borrow_mut().shadow_offset_x = value;
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-shadowoffsety>
    pub(super) fn shadow_offset_y(&self) -> f64 {
        self.state.borrow().shadow_offset_y
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-shadowoffsety>
    pub(super) fn set_shadow_offset_y(&self, value: f64) {
        if !value.is_finite() || value == self.state.borrow().shadow_offset_y {
            return;
        }
        self.state.borrow_mut().shadow_offset_y = value;
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-shadowblur>
    pub(super) fn shadow_blur(&self) -> f64 {
        self.state.borrow().shadow_blur
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-shadowblur>
    pub(super) fn set_shadow_blur(&self, value: f64) {
        if !value.is_finite() || value < 0f64 || value == self.state.borrow().shadow_blur {
            return;
        }
        self.state.borrow_mut().shadow_blur = value;
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-shadowcolor>
    pub(super) fn shadow_color(&self) -> DOMString {
        let mut result = String::new();
        serialize(&self.state.borrow().shadow_color, &mut result).unwrap();
        DOMString::from(result)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-shadowcolor>
    pub(super) fn set_shadow_color(
        &self,
        cx: &mut JSContext,
        canvas: Option<&HTMLCanvasElement>,
        value: DOMString,
    ) {
        if let Ok(rgba) = self.parse_color(cx, canvas, &value) {
            self.state.borrow_mut().shadow_color = rgba;
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-strokestyle>
    pub(super) fn stroke_style(&self) -> StringOrCanvasGradientOrCanvasPattern {
        match self.state.borrow().stroke_style {
            CanvasFillOrStrokeStyle::Color(ref rgba) => {
                let mut result = String::new();
                serialize(rgba, &mut result).unwrap();
                StringOrCanvasGradientOrCanvasPattern::String(DOMString::from(result))
            },
            CanvasFillOrStrokeStyle::Gradient(ref gradient) => {
                StringOrCanvasGradientOrCanvasPattern::CanvasGradient(DomRoot::from_ref(gradient))
            },
            CanvasFillOrStrokeStyle::Pattern(ref pattern) => {
                StringOrCanvasGradientOrCanvasPattern::CanvasPattern(DomRoot::from_ref(pattern))
            },
        }
    }

    /// Sanderling: [`parse_color`], but for the last few colors without reading them again. Scripts
    /// often set the same ones for each small thing they draw, thousands of times for one frame.
    fn parse_color(
        &self,
        cx: &mut JSContext,
        canvas: Option<&HTMLCanvasElement>,
        string: &DOMString,
    ) -> Result<AbsoluteColor, ()> {
        const MOST: usize = 8;
        {
            let text = string.str();
            let known = self.known_colors.borrow();
            if let Some((_, color)) = known.iter().find(|(known, _)| **known == *text) {
                return Ok(*color);
            }
        }
        let color = parse_color(cx, canvas, string)?;
        let text = string.str();
        // Others can depend on the element, as `currentcolor` does, also in `rgb(from ...)`.
        let is_absolute = text.len() < 64 &&
            (text.starts_with('#') || text.starts_with("rgb")) &&
            !text.contains(['m', 'M']);
        if is_absolute {
            let mut known = self.known_colors.borrow_mut();
            known.truncate(MOST - 1);
            known.push_front((text.to_string(), color));
        }
        Ok(color)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-strokestyle>
    pub(super) fn set_stroke_style(
        &self,
        cx: &mut JSContext,
        canvas: Option<&HTMLCanvasElement>,
        value: StringOrCanvasGradientOrCanvasPattern,
    ) {
        match value {
            StringOrCanvasGradientOrCanvasPattern::String(string) => {
                if let Ok(rgba) = self.parse_color(cx, canvas, &string) {
                    self.state.borrow_mut().stroke_style = CanvasFillOrStrokeStyle::Color(rgba);
                }
            },
            StringOrCanvasGradientOrCanvasPattern::CanvasGradient(gradient) => {
                self.state.borrow_mut().stroke_style =
                    CanvasFillOrStrokeStyle::Gradient(Dom::from_ref(&*gradient));
            },
            StringOrCanvasGradientOrCanvasPattern::CanvasPattern(pattern) => {
                self.state.borrow_mut().stroke_style =
                    CanvasFillOrStrokeStyle::Pattern(Dom::from_ref(&*pattern));
                if !pattern.origin_is_clean() {
                    self.set_origin_clean(false);
                }
            },
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-strokestyle>
    pub(super) fn fill_style(&self) -> StringOrCanvasGradientOrCanvasPattern {
        match self.state.borrow().fill_style {
            CanvasFillOrStrokeStyle::Color(ref rgba) => {
                let mut result = String::new();
                serialize(rgba, &mut result).unwrap();
                StringOrCanvasGradientOrCanvasPattern::String(DOMString::from(result))
            },
            CanvasFillOrStrokeStyle::Gradient(ref gradient) => {
                StringOrCanvasGradientOrCanvasPattern::CanvasGradient(DomRoot::from_ref(gradient))
            },
            CanvasFillOrStrokeStyle::Pattern(ref pattern) => {
                StringOrCanvasGradientOrCanvasPattern::CanvasPattern(DomRoot::from_ref(pattern))
            },
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-strokestyle>
    pub(super) fn set_fill_style(
        &self,
        cx: &mut JSContext,
        canvas: Option<&HTMLCanvasElement>,
        value: StringOrCanvasGradientOrCanvasPattern,
    ) {
        match value {
            StringOrCanvasGradientOrCanvasPattern::String(string) => {
                if let Ok(rgba) = self.parse_color(cx, canvas, &string) {
                    self.state.borrow_mut().fill_style = CanvasFillOrStrokeStyle::Color(rgba);
                }
            },
            StringOrCanvasGradientOrCanvasPattern::CanvasGradient(gradient) => {
                self.state.borrow_mut().fill_style =
                    CanvasFillOrStrokeStyle::Gradient(Dom::from_ref(&*gradient));
            },
            StringOrCanvasGradientOrCanvasPattern::CanvasPattern(pattern) => {
                self.state.borrow_mut().fill_style =
                    CanvasFillOrStrokeStyle::Pattern(Dom::from_ref(&*pattern));
                if !pattern.origin_is_clean() {
                    self.set_origin_clean(false);
                }
            },
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-createlineargradient>
    pub(super) fn create_linear_gradient(
        &self,
        global: &GlobalScope,
        cx: &mut JSContext,
        x0: Finite<f64>,
        y0: Finite<f64>,
        x1: Finite<f64>,
        y1: Finite<f64>,
    ) -> DomRoot<CanvasGradient> {
        CanvasGradient::new(
            global,
            cx,
            CanvasGradientStyle::Linear(LinearGradientStyle::new(*x0, *y0, *x1, *y1, Vec::new())),
        )
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-createradialgradient>
    #[expect(clippy::too_many_arguments)]
    pub(super) fn create_radial_gradient(
        &self,
        global: &GlobalScope,
        cx: &mut JSContext,
        x0: Finite<f64>,
        y0: Finite<f64>,
        r0: Finite<f64>,
        x1: Finite<f64>,
        y1: Finite<f64>,
        r1: Finite<f64>,
    ) -> Fallible<DomRoot<CanvasGradient>> {
        if *r0 < 0. || *r1 < 0. {
            return Err(Error::IndexSize(None));
        }

        Ok(CanvasGradient::new(
            global,
            cx,
            CanvasGradientStyle::Radial(RadialGradientStyle::new(
                *x0,
                *y0,
                *r0,
                *x1,
                *y1,
                *r1,
                Vec::new(),
            )),
        ))
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-createconicgradient>
    pub(super) fn create_conic_gradient(
        &self,
        global: &GlobalScope,
        cx: &mut JSContext,
        angle: Finite<f64>,
        x: Finite<f64>,
        y: Finite<f64>,
    ) -> DomRoot<CanvasGradient> {
        let style = ConicGradientStyle {
            x: *x,
            y: *y,
            angle: *angle,
            stops: Vec::new(),
        };
        CanvasGradient::new(global, cx, CanvasGradientStyle::Conic(style))
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-createpattern>
    pub(super) fn create_pattern(
        &self,
        global: &GlobalScope,
        cx: &mut JSContext,
        image: CanvasImageSource,
        mut repetition: DOMString,
    ) -> Fallible<Option<DomRoot<CanvasPattern>>> {
        let snapshot = match image {
            CanvasImageSource::HTMLImageElement(ref image) => {
                // <https://html.spec.whatwg.org/multipage/#check-the-usability-of-the-image-argument>
                if !image.is_usable()? {
                    return Ok(None);
                }

                image
                    .get_raster_image_data()
                    .ok_or(Error::InvalidState(None))?
            },
            CanvasImageSource::HTMLVideoElement(ref video) => {
                // <https://html.spec.whatwg.org/multipage/#check-the-usability-of-the-image-argument>
                if !video.is_usable() {
                    return Ok(None);
                }

                video
                    .get_current_frame_data()
                    .ok_or(Error::InvalidState(None))?
            },
            CanvasImageSource::HTMLCanvasElement(ref canvas) => {
                // <https://html.spec.whatwg.org/multipage/#check-the-usability-of-the-image-argument>
                if canvas.get_size().is_empty() {
                    return Err(Error::InvalidState(None));
                }

                canvas.get_image_data().ok_or(Error::InvalidState(None))?
            },
            CanvasImageSource::ImageBitmap(ref bitmap) => {
                // <https://html.spec.whatwg.org/multipage/#check-the-usability-of-the-image-argument>
                if bitmap.is_detached() {
                    return Err(Error::InvalidState(None));
                }

                bitmap
                    .bitmap_data()
                    .clone()
                    .ok_or(Error::InvalidState(None))?
            },
            CanvasImageSource::OffscreenCanvas(ref canvas) => {
                // <https://html.spec.whatwg.org/multipage/#check-the-usability-of-the-image-argument>
                if canvas.get_size().is_empty() {
                    return Err(Error::InvalidState(None));
                }

                canvas.get_image_data().ok_or(Error::InvalidState(None))?
            },
            CanvasImageSource::CSSStyleValue(ref value) => value
                .get_url(self.base_url.clone())
                .and_then(|url| self.fetch_image_data(url, None))
                .ok_or(Error::InvalidState(None))?,
        };

        if repetition.is_empty() {
            repetition.push_str("repeat");
        }

        if let Ok(rep) = RepetitionStyle::from_str(&repetition.str()) {
            let size = snapshot.size();
            Ok(Some(CanvasPattern::new(
                global,
                cx,
                snapshot,
                size.cast(),
                rep,
                self.is_origin_clean(image),
            )))
        } else {
            Err(Error::Syntax(None))
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-save>
    pub(super) fn save(&self) {
        self.saved_states
            .borrow_mut()
            .push(self.state.borrow().clone());
        // Sanderling: the clips so far belong to the saved state. Otherwise `restore` removes them
        // as well.
        self.state.borrow_mut().clips_pushed = 0;
    }

    #[cfg_attr(crown, expect(crown::unrooted_must_root))]
    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-restore>
    pub(super) fn restore(&self) {
        let mut saved_states = self.saved_states.borrow_mut();
        if let Some(state) = saved_states.pop() {
            let clips_to_pop = self.state.borrow().clips_pushed;
            if clips_to_pop != 0 {
                self.send_canvas_command(CanvasCommand::PopClips(clips_to_pop));
            }
            self.state.borrow_mut().clone_from(&state);
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-globalalpha>
    pub(super) fn global_alpha(&self) -> f64 {
        self.state.borrow().global_alpha
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-globalalpha>
    pub(super) fn set_global_alpha(&self, alpha: f64) {
        if !alpha.is_finite() || !(0.0..=1.0).contains(&alpha) {
            return;
        }

        self.state.borrow_mut().global_alpha = alpha;
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-globalcompositeoperation>
    pub(super) fn global_composite_operation(&self) -> DOMString {
        match self.state.borrow().global_composition {
            CompositionOrBlending::Composition(op) => DOMString::from(op.to_string()),
            CompositionOrBlending::Blending(op) => DOMString::from(op.to_string()),
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-globalcompositeoperation>
    pub(super) fn set_global_composite_operation(&self, op_str: DOMString) {
        if let Ok(op) = CompositionOrBlending::from_str(&op_str.str()) {
            self.state.borrow_mut().global_composition = op;
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-imagesmoothingenabled>
    pub(super) fn image_smoothing_enabled(&self) -> bool {
        self.state.borrow().image_smoothing_enabled
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-imagesmoothingenabled>
    pub(super) fn set_image_smoothing_enabled(&self, value: bool) {
        self.state.borrow_mut().image_smoothing_enabled = value;
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-imagesmoothingquality>
    pub(super) fn image_smoothing_quality(&self) -> ImageSmoothingQuality {
        self.state.borrow().image_smoothing_quality
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-imagesmoothingquality>
    pub(super) fn set_image_smoothing_quality(&self, value: ImageSmoothingQuality) {
        self.state.borrow_mut().image_smoothing_quality = value;
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-filter>
    pub(super) fn filter(&self) -> DOMString {
        self.state.borrow().filter.clone()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-filter>
    pub(super) fn set_filter(&self, value: DOMString) {
        let filters = parse_filters(&value.str());
        if let Some(filters) = filters {
            let mut state = self.state.borrow_mut();
            state.filters = filters;
            state.filter = value;
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-letterspacing>
    pub(super) fn letter_spacing(&self) -> DOMString {
        self.state.borrow().letter_spacing.write().into()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-letterspacing>
    pub(super) fn set_letter_spacing(&self, value: DOMString) {
        if let Some(spacing) = TextSpacing::parse(&value.str()) {
            self.state.borrow_mut().letter_spacing = spacing;
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-wordspacing>
    pub(super) fn word_spacing(&self) -> DOMString {
        self.state.borrow().word_spacing.write().into()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-wordspacing>
    pub(super) fn set_word_spacing(&self, value: DOMString) {
        if let Some(spacing) = TextSpacing::parse(&value.str()) {
            self.state.borrow_mut().word_spacing = spacing;
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-fontkerning>
    pub(super) fn font_kerning(&self) -> CanvasFontKerning {
        self.state.borrow().font_kerning
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-fontkerning>
    pub(super) fn set_font_kerning(&self, value: CanvasFontKerning) {
        self.state.borrow_mut().font_kerning = value;
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-fontstretch>
    pub(super) fn font_stretch(&self) -> CanvasFontStretch {
        self.state.borrow().font_stretch
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-fontstretch>
    pub(super) fn set_font_stretch(&self, value: CanvasFontStretch) {
        self.state.borrow_mut().font_stretch = value;
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-fontvariantcaps>
    pub(super) fn font_variant_caps(&self) -> CanvasFontVariantCaps {
        self.state.borrow().font_variant_caps
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-fontvariantcaps>
    pub(super) fn set_font_variant_caps(&self, value: CanvasFontVariantCaps) {
        self.state.borrow_mut().font_variant_caps = value;
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-textrendering>
    pub(super) fn text_rendering(&self) -> CanvasTextRendering {
        self.state.borrow().text_rendering
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-textrendering>
    pub(super) fn set_text_rendering(&self, value: CanvasTextRendering) {
        self.state.borrow_mut().text_rendering = value;
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-lang>
    pub(super) fn lang(&self) -> DOMString {
        self.state.borrow().lang.clone()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-lang>
    pub(super) fn set_lang(&self, value: DOMString) {
        self.state.borrow_mut().lang = value;
    }

    /// Added for Sanderling: whether text runs from right to left. What scripts have changed since the
    /// last layout is not known here, as text must not wait for another one.
    fn is_rtl(&self, canvas: Option<&HTMLCanvasElement>) -> bool {
        match self.state.borrow().direction {
            CanvasDirection::Ltr => false,
            CanvasDirection::Rtl => true,
            CanvasDirection::Inherit => canvas
                .and_then(|canvas| canvas.upcast::<Element>().style_without_reflow())
                .is_some_and(|style| !style.writing_mode.is_bidi_ltr()),
        }
    }

    fn text_spacings(&self, font_size: Au) -> TextSpacings {
        let state = self.state.borrow();
        TextSpacings {
            letters: state.letter_spacing.to_au(font_size),
            words: state.word_spacing.to_au(font_size),
            has_kerning: state.font_kerning != CanvasFontKerning::None,
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-filltext>
    #[expect(clippy::too_many_arguments)]
    pub(super) fn fill_text(
        &self,
        cx: &mut JSContext,
        global_scope: &GlobalScope,
        canvas: Option<&HTMLCanvasElement>,
        text: DOMString,
        x: f64,
        y: f64,
        max_width: Option<f64>,
    ) {
        // Step 1: If any of the arguments are infinite or NaN, then return.
        if !x.is_finite() ||
            !y.is_finite() ||
            max_width.is_some_and(|max_width| !max_width.is_finite())
        {
            return;
        }

        if self.state.borrow().font_style.is_none() {
            self.set_font(
                cx,
                global_scope,
                canvas,
                CanvasContextState::DEFAULT_FONT_STYLE.into(),
            )
        }
        let size = self.font_style().font_size.computed_size().px() as f64;

        let Some((bounds, text_run)) = self.text_with_size(
            global_scope,
            &text.str(),
            Point2D::new(x, y),
            size,
            max_width,
            self.is_rtl(canvas),
        ) else {
            return;
        };
        self.send_canvas_command(CanvasCommand::FillText(
            bounds,
            text_run,
            self.state.borrow().fill_style.to_fill_or_stroke_style(),
            self.state.borrow().shadow_options(),
            self.state.borrow().composition_options(),
            self.state.borrow().transform,
        ));
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-stroketext>
    #[expect(clippy::too_many_arguments)]
    pub(super) fn stroke_text(
        &self,
        cx: &mut JSContext,
        global_scope: &GlobalScope,
        canvas: Option<&HTMLCanvasElement>,
        text: DOMString,
        x: f64,
        y: f64,
        max_width: Option<f64>,
    ) {
        // Step 1: If any of the arguments are infinite or NaN, then return.
        if !x.is_finite() ||
            !y.is_finite() ||
            max_width.is_some_and(|max_width| !max_width.is_finite())
        {
            return;
        }

        if self.state.borrow().font_style.is_none() {
            self.set_font(
                cx,
                global_scope,
                canvas,
                CanvasContextState::DEFAULT_FONT_STYLE.into(),
            )
        }
        let size = self.font_style().font_size.computed_size().px() as f64;

        let Some((bounds, text_run)) = self.text_with_size(
            global_scope,
            &text.str(),
            Point2D::new(x, y),
            size,
            max_width,
            self.is_rtl(canvas),
        ) else {
            return;
        };
        self.send_canvas_command(CanvasCommand::StrokeText(
            bounds,
            text_run,
            self.state.borrow().stroke_style.to_fill_or_stroke_style(),
            self.state.borrow().line_options(),
            self.state.borrow().shadow_options(),
            self.state.borrow().composition_options(),
            self.state.borrow().transform,
        ));
    }

    /// <https://html.spec.whatwg.org/multipage/#text-preparation-algorithm>
    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-measuretext>
    /// <https://html.spec.whatwg.org/multipage/#textmetrics>
    pub(super) fn measure_text(
        &self,
        global: &GlobalScope,
        canvas: Option<&HTMLCanvasElement>,
        text: DOMString,
        cx: &mut JSContext,
    ) -> DomRoot<TextMetrics> {
        // > Step 1: If maxWidth was provided but is less than or equal to zero or equal to NaN, then return an empty array.0
        // Max width is not provided for `measureText()`.

        // > Step 2: Replace all ASCII whitespace in text with U+0020 SPACE characters.
        let text = replace_ascii_whitespace(&text.str());

        // > Step 3: Let font be the current font of target, as given by that object's font
        // > attribute.
        if self.state.borrow().font_style.is_none() {
            self.set_font(
                cx,
                global,
                canvas,
                CanvasContextState::DEFAULT_FONT_STYLE.into(),
            );
        }

        let font_context = &global.font_context();
        let font_style = self.font_style();
        let font_size = font_style.font_size.computed_size().px();
        let spacings = self.text_spacings(Au::from_f32_px(font_size));
        let font_group = font_context.font_group(font_style);
        let Some(font) = font_group.first(font_context) else {
            warn!("Could not measure canvas text, because there was no first font.");
            return TextMetrics::new(global, cx, 0., 0., 0., 0., 0., 0., 0., 0., 0., 0., 0., 0.);
        };
        let ascent = font.metrics().ascent.to_f64_px();
        let descent = font.metrics().descent.to_f64_px();
        let is_rtl = self.is_rtl(canvas);
        let runs = self.build_unshaped_text_runs(font_context, &text, &font_group, is_rtl);

        let mut total_advance = 0.0;
        let shaped_runs: Vec<_> = runs
            .into_iter()
            .filter_map(|unshaped_text_run| {
                let text_run = unshaped_text_run.into_shaped_text_run(total_advance, spacings)?;
                total_advance += text_run.advance;
                Some(text_run)
            })
            .collect();

        let bounding_box = shaped_runs
            .iter()
            .map(|text_run| text_run.bounds)
            .reduce(|a, b| a.union(&b))
            .unwrap_or_default();

        let baseline = baselines_of(&font);
        let ideographic_baseline = baseline.ideographic_baseline as f64;
        let alphabetic_baseline = baseline.alphabetic_baseline as f64;
        let hanging_baseline = baseline.hanging_baseline as f64;

        let state = self.state.borrow();
        let anchor_x = match state.text_align {
            CanvasTextAlign::Start if is_rtl => total_advance,
            CanvasTextAlign::End if !is_rtl => total_advance,
            CanvasTextAlign::Center => total_advance / 2.,
            CanvasTextAlign::Right => total_advance,
            _ => 0.,
        } as f64;
        let anchor_y = match state.text_baseline {
            CanvasTextBaseline::Top => ascent,
            CanvasTextBaseline::Hanging => hanging_baseline,
            CanvasTextBaseline::Ideographic => ideographic_baseline,
            CanvasTextBaseline::Middle => (ascent - descent) / 2.,
            CanvasTextBaseline::Alphabetic => alphabetic_baseline,
            CanvasTextBaseline::Bottom => -descent,
        };

        let em_scale = match ascent + descent {
            height if height > 0. => font_size as f64 / height,
            _ => 1.,
        };
        TextMetrics::new(
            global,
            cx,
            total_advance as f64,
            anchor_x - bounding_box.min_x(),
            bounding_box.max_x() - anchor_x,
            // Sanderling: first the font's box, then that of the text.
            ascent - anchor_y,
            descent + anchor_y,
            bounding_box.max_y() - anchor_y,
            anchor_y - bounding_box.min_y(),
            // The ascent and descent of the font, scaled to add up to its size.
            ascent * em_scale - anchor_y,
            descent * em_scale + anchor_y,
            hanging_baseline - anchor_y,
            alphabetic_baseline - anchor_y,
            ideographic_baseline - anchor_y,
        )
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-font>
    pub(super) fn set_font(
        &self,
        cx: &mut JSContext,
        global_scope: &GlobalScope,
        canvas: Option<&HTMLCanvasElement>,
        value: DOMString,
    ) {
        let resolved_font_style = match canvas {
            Some(canvas) => {
                let node = canvas.upcast::<Node>();
                let window = canvas.owner_window();

                window.resolved_font_style_query(cx, node, String::from(value))
            },
            None => resolve_offscreen_font(global_scope.api_base_url(), &value.str()),
        };

        let Some(font_style) = resolved_font_style else {
            return;
        };

        self.state.borrow_mut().font_style = Some(font_style);
    }

    fn font_style(&self) -> ServoArc<Font> {
        let state = self.state.borrow();
        let style = state
            .font_style
            .clone()
            .unwrap_or_else(|| ServoArc::new(Font::initial_values()));
        // Sanderling: what the page has set besides the font.
        let is_plain = state.font_stretch == CanvasFontStretch::Normal &&
            state.font_variant_caps == CanvasFontVariantCaps::Normal &&
            state.lang == "inherit";
        if is_plain {
            return style;
        }
        let mut style = (*style).clone();
        let width = match state.font_stretch {
            CanvasFontStretch::Normal => None,
            CanvasFontStretch::Ultra_condensed => Some(50.),
            CanvasFontStretch::Extra_condensed => Some(62.5),
            CanvasFontStretch::Condensed => Some(75.),
            CanvasFontStretch::Semi_condensed => Some(87.5),
            CanvasFontStretch::Semi_expanded => Some(112.5),
            CanvasFontStretch::Expanded => Some(125.),
            CanvasFontStretch::Extra_expanded => Some(150.),
            CanvasFontStretch::Ultra_expanded => Some(200.),
        };
        if let Some(width) = width {
            style.set_font_width(computed_font::FontWidth::from_percentage(width / 100.));
        }
        let caps = match state.font_variant_caps {
            CanvasFontVariantCaps::Normal => None,
            CanvasFontVariantCaps::Small_caps => Some(FontVariantCaps::SmallCaps),
            CanvasFontVariantCaps::All_small_caps => Some(FontVariantCaps::AllSmallCaps),
            CanvasFontVariantCaps::Petite_caps => Some(FontVariantCaps::PetiteCaps),
            CanvasFontVariantCaps::All_petite_caps => Some(FontVariantCaps::AllPetiteCaps),
            CanvasFontVariantCaps::Unicase => Some(FontVariantCaps::Unicase),
            CanvasFontVariantCaps::Titling_caps => Some(FontVariantCaps::TitlingCaps),
        };
        if let Some(caps) = caps {
            style.set_font_variant_caps(caps);
        }
        if state.lang != "inherit" {
            style._x_lang = computed_font::XLang(Atom::from(&*state.lang.str()));
        }
        ServoArc::new(style)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-font>
    pub(super) fn font(&self) -> DOMString {
        self.state.borrow().font_style.as_ref().map_or_else(
            || CanvasContextState::DEFAULT_FONT_STYLE.into(),
            |style| {
                let mut result = String::new();
                serialize_font(style, &mut result).unwrap();
                DOMString::from(result)
            },
        )
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-textalign>
    pub(super) fn text_align(&self) -> CanvasTextAlign {
        self.state.borrow().text_align
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-textalign>
    pub(super) fn set_text_align(&self, value: CanvasTextAlign) {
        self.state.borrow_mut().text_align = value;
    }

    pub(super) fn text_baseline(&self) -> CanvasTextBaseline {
        self.state.borrow().text_baseline
    }

    pub(super) fn set_text_baseline(&self, value: CanvasTextBaseline) {
        self.state.borrow_mut().text_baseline = value;
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-direction>
    pub(super) fn direction(&self) -> CanvasDirection {
        self.state.borrow().direction
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-direction>
    pub(super) fn set_direction(&self, value: CanvasDirection) {
        self.state.borrow_mut().direction = value;
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-linewidth>
    pub(super) fn line_width(&self) -> f64 {
        self.state.borrow().line_width
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-linewidth>
    pub(super) fn set_line_width(&self, width: f64) {
        if !width.is_finite() || width <= 0.0 {
            return;
        }

        self.state.borrow_mut().line_width = width;
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-linecap>
    pub(super) fn line_cap(&self) -> CanvasLineCap {
        match self.state.borrow().line_cap {
            LineCapStyle::Butt => CanvasLineCap::Butt,
            LineCapStyle::Round => CanvasLineCap::Round,
            LineCapStyle::Square => CanvasLineCap::Square,
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-linecap>
    pub(super) fn set_line_cap(&self, cap: CanvasLineCap) {
        let line_cap = match cap {
            CanvasLineCap::Butt => LineCapStyle::Butt,
            CanvasLineCap::Round => LineCapStyle::Round,
            CanvasLineCap::Square => LineCapStyle::Square,
        };
        self.state.borrow_mut().line_cap = line_cap;
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-linejoin>
    pub(super) fn line_join(&self) -> CanvasLineJoin {
        match self.state.borrow().line_join {
            LineJoinStyle::Round => CanvasLineJoin::Round,
            LineJoinStyle::Bevel => CanvasLineJoin::Bevel,
            LineJoinStyle::Miter => CanvasLineJoin::Miter,
        }
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-linejoin>
    pub(super) fn set_line_join(&self, join: CanvasLineJoin) {
        let line_join = match join {
            CanvasLineJoin::Round => LineJoinStyle::Round,
            CanvasLineJoin::Bevel => LineJoinStyle::Bevel,
            CanvasLineJoin::Miter => LineJoinStyle::Miter,
        };
        self.state.borrow_mut().line_join = line_join;
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-miterlimit>
    pub(super) fn miter_limit(&self) -> f64 {
        self.state.borrow().miter_limit
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-miterlimit>
    pub(super) fn set_miter_limit(&self, limit: f64) {
        if !limit.is_finite() || limit <= 0.0 {
            return;
        }

        self.state.borrow_mut().miter_limit = limit;
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-getlinedash>
    pub(super) fn line_dash(&self) -> Vec<f64> {
        // > return a sequence whose values are the values of
        // > the object's dash list, in the same order.
        self.state.borrow().line_dash.clone()
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-setlinedash>
    pub(super) fn set_line_dash(&self, segments: Vec<f64>) {
        // > If any value in segments is not finite (e.g. an Infinity or a NaN value),
        // > or if any value is negative (less than zero), then return (without throwing
        // > an exception; user agents could show a message on a developer console,
        // > though, as that would be helpful for debugging).
        if segments
            .iter()
            .any(|segment| !segment.is_finite() || *segment < 0.0)
        {
            return;
        }

        // > If the number of elements in segments is odd, then let segments
        // > be the concatenation of two copies of segments.
        let mut line_dash: Vec<_> = segments.clone();
        if segments.len() & 1 == 1 {
            line_dash.extend(line_dash.clone());
        }

        // > Let the object's dash list be segments.
        self.state.borrow_mut().line_dash = line_dash.clone();
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-linedashoffset>
    pub(super) fn line_dash_offset(&self) -> f64 {
        // > On getting, it must return the current value.
        self.state.borrow().line_dash_offset
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-linedashoffset?
    pub(super) fn set_line_dash_offset(&self, offset: f64) {
        // > On setting, infinite and NaN values must be ignored,
        // > leaving the value unchanged;
        if !offset.is_finite() {
            return;
        }

        // > other values must change the current value to the new value.
        self.state.borrow_mut().line_dash_offset = offset;
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-createimagedata>
    pub(super) fn create_image_data(
        &self,
        cx: &mut JSContext,
        global: &GlobalScope,
        sw: i32,
        sh: i32,
        color_space: PredefinedColorSpace,
    ) -> Fallible<DomRoot<ImageData>> {
        if sw == 0 || sh == 0 {
            return Err(Error::IndexSize(None));
        }
        ImageData::new_blank(cx, global, sw.unsigned_abs(), sh.unsigned_abs(), color_space)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-createimagedata>
    pub(super) fn create_image_data_(
        &self,
        cx: &mut JSContext,
        global: &GlobalScope,
        imagedata: &ImageData,
    ) -> Fallible<DomRoot<ImageData>> {
        ImageData::new_blank(
            cx,
            global,
            imagedata.Width(),
            imagedata.Height(),
            imagedata.ColorSpace(),
        )
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-getimagedata>
    #[expect(clippy::too_many_arguments)]
    pub(super) fn get_image_data(
        &self,
        cx: &mut JSContext,
        canvas_size: Size2D<u32>,
        global: &GlobalScope,
        sx: i32,
        sy: i32,
        sw: i32,
        sh: i32,
        color_space: PredefinedColorSpace,
    ) -> Fallible<DomRoot<ImageData>> {
        // FIXME(nox): There are many arithmetic operations here that can
        // overflow or underflow, this should probably be audited.

        if sw == 0 || sh == 0 {
            return Err(Error::IndexSize(None));
        }

        if !self.origin_is_clean() {
            return Err(Error::Security(None));
        }

        let (origin, size) = adjust_size_sign(Point2D::new(sx, sy), Size2D::new(sw, sh));
        let image_data = ImageData::new_blank(cx, global, size.width, size.height, color_space)?;
        // Nothing to copy if all the pixels are outside the canvas surface.
        if let Some(read_rect) = pixels::clip(origin, size, canvas_size) &&
            self.is_paintable()
        {
            let (sender, receiver) = generic_channel::channel().unwrap();
            self.send_canvas_command_immediate(CanvasCommand::GetImageData(
                Some(read_rect),
                sender,
            ));

            let snapshot = receiver.recv().unwrap().to_owned();
            // Sanderling: straight into the page's array. The snapshot may be shared with an
            // image bitmap, and changing it or making a vector of it would copy it.
            let at = read_rect.origin.to_i64() - origin.to_i64();
            image_data.write_pixels(cx.no_gc(), &snapshot, at.to_point().to_usize())?;
        }
        Ok(image_data)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-putimagedata>
    pub(super) fn put_image_data(
        &self,
        no_gc: &NoGC,
        canvas_size: Size2D<u32>,
        imagedata: &ImageData,
        dx: i32,
        dy: i32,
    ) {
        self.put_image_data_(
            no_gc,
            canvas_size,
            imagedata,
            dx,
            dy,
            0,
            0,
            imagedata.Width() as i32,
            imagedata.Height() as i32,
        )
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-putimagedata>
    #[expect(clippy::too_many_arguments)]
    pub(super) fn put_image_data_(
        &self,
        no_gc: &NoGC,
        canvas_size: Size2D<u32>,
        imagedata: &ImageData,
        dx: i32,
        dy: i32,
        dirty_x: i32,
        dirty_y: i32,
        dirty_width: i32,
        dirty_height: i32,
    ) {
        if !self.is_paintable() {
            return;
        }

        // FIXME(nox): There are many arithmetic operations here that can
        // overflow or underflow, this should probably be audited.

        let imagedata_size = Size2D::new(imagedata.Width(), imagedata.Height());
        if imagedata_size.area() == 0 {
            return;
        }

        // Step 1.
        // Done later.

        // Step 2.
        // TODO: throw InvalidState if buffer is detached.

        // Steps 3-6.
        let (src_origin, src_size) = adjust_size_sign(
            Point2D::new(dirty_x, dirty_y),
            Size2D::new(dirty_width, dirty_height),
        );
        let src_rect = match pixels::clip(src_origin, src_size.to_u32(), imagedata_size.to_u32()) {
            Some(rect) => rect,
            None => return,
        };
        // By clipping to the canvas surface, we avoid sending any pixel
        // that would fall outside it.
        let offset = Vector2D::new(dx as i64, dy as i64);
        let Some(dst_rect) = src_rect
            .to_i64()
            .translate(offset)
            .intersection(&Rect::from_size(canvas_size.to_i64()))
        else {
            return;
        };
        let src_origin = (dst_rect.origin - offset).to_u32();
        let dst_rect = dst_rect.to_u32();

        // Step 7.
        let snapshot =
            imagedata.get_snapshot_rect(no_gc, Rect::new(src_origin, dst_rect.size));
        // Flushing is not required for correctness, but optimization heuristics for heavy command.
        self.send_canvas_command_immediate(CanvasCommand::PutImageData(
            dst_rect,
            snapshot.into_shared(),
        ));
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-drawimage>
    pub(super) fn draw_image(
        &self,
        canvas: Option<&HTMLCanvasElement>,
        image: CanvasImageSource,
        dx: f64,
        dy: f64,
    ) -> ErrorResult {
        if !(dx.is_finite() && dy.is_finite()) {
            return Ok(());
        }

        self.draw_image_internal(canvas, image, 0f64, 0f64, None, None, dx, dy, None, None)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-drawimage>
    pub(super) fn draw_image_(
        &self,
        canvas: Option<&HTMLCanvasElement>,
        image: CanvasImageSource,
        dx: f64,
        dy: f64,
        dw: f64,
        dh: f64,
    ) -> ErrorResult {
        if !(dx.is_finite() && dy.is_finite() && dw.is_finite() && dh.is_finite()) {
            return Ok(());
        }

        self.draw_image_internal(
            canvas,
            image,
            0f64,
            0f64,
            None,
            None,
            dx,
            dy,
            Some(dw),
            Some(dh),
        )
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-drawimage>
    #[expect(clippy::too_many_arguments)]
    pub(super) fn draw_image__(
        &self,
        canvas: Option<&HTMLCanvasElement>,
        image: CanvasImageSource,
        sx: f64,
        sy: f64,
        sw: f64,
        sh: f64,
        dx: f64,
        dy: f64,
        dw: f64,
        dh: f64,
    ) -> ErrorResult {
        if !(sx.is_finite() &&
            sy.is_finite() &&
            sw.is_finite() &&
            sh.is_finite() &&
            dx.is_finite() &&
            dy.is_finite() &&
            dw.is_finite() &&
            dh.is_finite())
        {
            return Ok(());
        }

        self.draw_image_internal(
            canvas,
            image,
            sx,
            sy,
            Some(sw),
            Some(sh),
            dx,
            dy,
            Some(dw),
            Some(dh),
        )
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-beginpath>
    pub(super) fn begin_path(&self) {
        *self.current_default_path.borrow_mut() = Path::new();
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-fill>
    pub(super) fn fill(&self, fill_rule: CanvasFillRule) {
        let path = self.current_default_path.borrow().clone();
        self.fill_(path, fill_rule);
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-fill>
    pub(super) fn fill_(&self, path: Path, fill_rule: CanvasFillRule) {
        let style = self.state.borrow().fill_style.to_fill_or_stroke_style();
        self.send_canvas_command(CanvasCommand::FillPath(
            style,
            path,
            fill_rule.convert(),
            self.state.borrow().shadow_options(),
            self.state.borrow().composition_options(),
            self.state.borrow().transform,
        ));
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-stroke>
    pub(super) fn stroke(&self) {
        let path = self.current_default_path.borrow().clone();
        self.stroke_(path);
    }

    pub(super) fn stroke_(&self, path: Path) {
        let Some(path) = path.without_dots() else {
            return;
        };
        let style = self.state.borrow().stroke_style.to_fill_or_stroke_style();
        self.send_canvas_command(CanvasCommand::StrokePath(
            path,
            style,
            self.state.borrow().line_options(),
            self.state.borrow().shadow_options(),
            self.state.borrow().composition_options(),
            self.state.borrow().transform,
        ));
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-clip>
    pub(super) fn clip(&self, fill_rule: CanvasFillRule) {
        let path = self.current_default_path.borrow().clone();
        self.clip_(path, fill_rule);
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-clip>
    pub(super) fn clip_(&self, path: Path, fill_rule: CanvasFillRule) {
        self.state.borrow_mut().clips_pushed += 1;
        self.send_canvas_command(CanvasCommand::ClipPath(
            path,
            fill_rule.convert(),
            self.state.borrow().transform,
        ));
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-ispointinpath>
    pub(super) fn is_point_in_path(
        &self,
        global: &GlobalScope,
        x: f64,
        y: f64,
        fill_rule: CanvasFillRule,
    ) -> bool {
        let mut path = self.current_default_path.borrow().clone();
        path.transform(self.state.borrow().transform.cast());
        self.is_point_in_path_(global, path, x, y, fill_rule)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-ispointinpath>
    pub(super) fn is_point_in_path_(
        &self,
        _global: &GlobalScope,
        path: Path,
        x: f64,
        y: f64,
        fill_rule: CanvasFillRule,
    ) -> bool {
        let fill_rule = match fill_rule {
            CanvasFillRule::Nonzero => FillRule::Nonzero,
            CanvasFillRule::Evenodd => FillRule::Evenodd,
        };
        path.is_point_in_path(x, y, fill_rule)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-ispointinstroke>
    pub(super) fn is_point_in_stroke(&self, x: f64, y: f64) -> bool {
        let path = self.current_default_path.borrow().clone();
        self.is_point_in_stroke_(path, x, y)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-ispointinstroke>
    pub(super) fn is_point_in_stroke_(&self, path: Path, x: f64, y: f64) -> bool {
        let state = self.state.borrow();
        // The transformation also changes the shape of the line, but not where the point is.
        let Some(inverse) = state.transform.inverse() else {
            return false;
        };
        let point = inverse.transform_point(Point2D::new(x, y));
        path.is_point_in_stroke(point.x, point.y, &state.line_options())
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-scale>
    pub(super) fn scale(&self, x: f64, y: f64) {
        if !(x.is_finite() && y.is_finite()) {
            return;
        }

        let transform = self.state.borrow().transform;
        self.update_transform(transform.pre_scale(x, y))
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-rotate>
    pub(super) fn rotate(&self, angle: f64) {
        if angle == 0.0 || !angle.is_finite() {
            return;
        }

        let (sin, cos) = (angle.sin(), angle.cos());
        let transform = self.state.borrow().transform;
        self.update_transform(Transform2D::new(cos, sin, -sin, cos, 0.0, 0.0).then(&transform))
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-translate>
    pub(super) fn translate(&self, x: f64, y: f64) {
        if !(x.is_finite() && y.is_finite()) {
            return;
        }

        let transform = self.state.borrow().transform;
        self.update_transform(transform.pre_translate(vec2(x, y)))
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-transform>
    pub(super) fn transform(&self, a: f64, b: f64, c: f64, d: f64, e: f64, f: f64) {
        if !(a.is_finite() &&
            b.is_finite() &&
            c.is_finite() &&
            d.is_finite() &&
            e.is_finite() &&
            f.is_finite())
        {
            return;
        }

        let transform = self.state.borrow().transform;
        self.update_transform(Transform2D::new(a, b, c, d, e, f).then(&transform))
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-gettransform>
    pub(super) fn get_transform(
        &self,
        global: &GlobalScope,
        cx: &mut JSContext,
    ) -> DomRoot<DOMMatrix> {
        let transform = self.state.safe_borrow_mut(cx.no_gc()).transform;
        DOMMatrix::new(cx, global, true, transform.to_3d())
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-settransform>
    pub(super) fn set_transform(&self, a: f64, b: f64, c: f64, d: f64, e: f64, f: f64) {
        // Step 1. If any of the arguments are infinite or NaN, then return.
        if !a.is_finite() ||
            !b.is_finite() ||
            !c.is_finite() ||
            !d.is_finite() ||
            !e.is_finite() ||
            !f.is_finite()
        {
            return;
        }

        // Step 2. Reset the current transformation matrix to the matrix described by:
        self.update_transform(Transform2D::new(a, b, c, d, e, f))
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-settransform-matrix>
    pub(super) fn set_transform_(&self, transform: &DOMMatrix2DInit) -> ErrorResult {
        // Step 1. Let matrix be the result of creating a DOMMatrix from the 2D
        // dictionary transform.
        let matrix = dommatrix2dinit_to_matrix(transform)?;

        // Step 2. If one or more of matrix's m11 element, m12 element, m21
        // element, m22 element, m41 element, or m42 element are infinite or
        // NaN, then return.
        if !matrix.m11.is_finite() ||
            !matrix.m12.is_finite() ||
            !matrix.m21.is_finite() ||
            !matrix.m22.is_finite() ||
            !matrix.m31.is_finite() ||
            !matrix.m32.is_finite()
        {
            return Ok(());
        }

        // Step 3. Reset the current transformation matrix to matrix.
        self.update_transform(matrix.cast());
        Ok(())
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-resettransform>
    pub(super) fn reset_transform(&self) {
        self.update_transform(Transform2D::identity())
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-closepath>
    pub(super) fn close_path(&self) {
        self.current_default_path.borrow_mut().close_path();
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-moveto>
    pub(super) fn move_to(&self, x: f64, y: f64) {
        self.current_default_path.borrow_mut().move_to(x, y);
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-lineto>
    pub(super) fn line_to(&self, x: f64, y: f64) {
        self.current_default_path.borrow_mut().line_to(x, y);
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-rect>
    pub(super) fn rect(&self, x: f64, y: f64, width: f64, height: f64) {
        self.current_default_path
            .borrow_mut()
            .rect(x, y, width, height);
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-roundrect>
    pub(super) fn round_rect(
        &self,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        radii: UnrestrictedDoubleOrDOMPointInitOrUnrestrictedDoubleOrDOMPointInitSequence,
    ) -> ErrorResult {
        let radii = round_rect_radii(&radii);
        self.current_default_path
            .borrow_mut()
            .round_rect(x, y, width, height, &radii)
            .map_err(round_rect_error)
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-quadraticcurveto>
    pub(super) fn quadratic_curve_to(&self, cpx: f64, cpy: f64, x: f64, y: f64) {
        self.current_default_path
            .borrow_mut()
            .quadratic_curve_to(cpx, cpy, x, y);
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-beziercurveto>
    pub(super) fn bezier_curve_to(
        &self,
        cp1x: f64,
        cp1y: f64,
        cp2x: f64,
        cp2y: f64,
        x: f64,
        y: f64,
    ) {
        self.current_default_path
            .borrow_mut()
            .bezier_curve_to(cp1x, cp1y, cp2x, cp2y, x, y);
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-arc>
    pub(super) fn arc(
        &self,
        x: f64,
        y: f64,
        r: f64,
        start: f64,
        end: f64,
        ccw: bool,
    ) -> ErrorResult {
        self.current_default_path
            .borrow_mut()
            .arc(x, y, r, start, end, ccw)
            .map_err(|_| Error::IndexSize(None))
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-arcto>
    pub(super) fn arc_to(&self, cp1x: f64, cp1y: f64, cp2x: f64, cp2y: f64, r: f64) -> ErrorResult {
        self.current_default_path
            .borrow_mut()
            .arc_to(cp1x, cp1y, cp2x, cp2y, r)
            .map_err(|_| Error::IndexSize(None))
    }

    /// <https://html.spec.whatwg.org/multipage/#dom-context-2d-ellipse>
    #[expect(clippy::too_many_arguments)]
    pub(super) fn ellipse(
        &self,
        x: f64,
        y: f64,
        rx: f64,
        ry: f64,
        rotation: f64,
        start: f64,
        end: f64,
        ccw: bool,
    ) -> ErrorResult {
        self.current_default_path
            .borrow_mut()
            .ellipse(x, y, rx, ry, rotation, start, end, ccw)
            .map_err(|_| Error::IndexSize(None))
    }

    fn text_with_size(
        &self,
        global_scope: &GlobalScope,
        text: &str,
        origin: Point2D<f64>,
        size: f64,
        max_width: Option<f64>,
        is_rtl: bool,
    ) -> Option<(Rect<f64>, Vec<TextRun>)> {
        let font_context = &global_scope.font_context();

        // Step 1: If maxWidth was provided but is less than or equal to zero or equal to NaN, then return an empty array.
        if max_width.is_some_and(|max_width| max_width.is_nan() || max_width <= 0.) {
            return None;
        }

        // > Step 2: Replace all ASCII whitespace in text with U+0020 SPACE characters.
        let text = replace_ascii_whitespace(text);

        // > Step 3: Let font be the current font of target, as given by that object's font
        // > attribute.
        let font_style = self.font_style();
        let spacings = self.text_spacings(Au::from_f64_px(size));
        let font_group = font_context.font_group_with_size(font_style, Au::from_f64_px(size));
        let Some(first_font) = font_group.first(font_context) else {
            warn!("Could not render canvas text, because there was no first font.");
            return None;
        };

        let runs = self.build_unshaped_text_runs(font_context, &text, &font_group, is_rtl);

        // TODO: This doesn't do any kind of line layout at all. In particular, there needs
        // to be some alignment along a baseline.
        let mut total_advance = 0.0;
        let mut shaped_runs: Vec<_> = runs
            .into_iter()
            .filter_map(|unshaped_text_run| {
                let text_run = unshaped_text_run.into_shaped_text_run(total_advance, spacings)?;
                total_advance += text_run.advance;
                Some(text_run)
            })
            .collect();

        // > Step 6: If maxWidth was provided and the hypothetical width of the inline box in the
        // > hypothetical line box is greater than maxWidth CSS pixels, then change font to have a
        // > more condensed font (if one is available or if a reasonably readable one can be
        // > synthesized by applying a horizontal scale factor to the font) or a smaller font, and
        // > return to the previous step.
        //
        // TODO: We only try decreasing the font size here. Eventually it would make sense to use
        // other methods to try to decrease the size, such as finding a narrower font or decreasing
        // spacing.
        let total_advance = total_advance as f64;
        if let Some(max_width) = max_width {
            let new_size = (max_width / total_advance * size).floor().max(5.);
            if total_advance > max_width && new_size != size {
                return self.text_with_size(global_scope, &text, origin, new_size, Some(max_width), is_rtl);
            }
        }

        // > Step 7: Find the anchor point for the line of text.
        let start =
            self.find_anchor_point_for_line_of_text(origin, &first_font, total_advance, is_rtl);

        // > Step 8: Let result be an array constructed by iterating over each glyph in the inline box
        // > from left to right (if any), adding to the array, for each glyph, the shape of the glyph
        // > as it is in the inline box, positioned on a coordinate space using CSS pixels with its
        // > origin is at the anchor point.
        let mut bounds: Option<Rect<f64>> = None;
        for text_run in shaped_runs.iter_mut() {
            for glyph_and_position in text_run.glyphs_and_positions.iter_mut() {
                glyph_and_position.point += Vector2D::new(start.x as f32, start.y as f32);
            }
            bounds = Some(bounds.map_or(text_run.bounds, |all| all.union(&text_run.bounds)));
        }
        // Sanderling: in fonts, larger numbers are further up.
        let bounds = bounds.map(|bounds| {
            Rect::new(Point2D::new(bounds.origin.x, -bounds.max_y()), bounds.size)
        });

        Some((
            bounds
                .unwrap_or_default()
                .translate(start.to_vector().cast_unit()),
            shaped_runs,
        ))
    }

    fn build_unshaped_text_runs<'text>(
        &self,
        font_context: &FontContext,
        text: &'text str,
        font_group: &FontGroup,
        is_rtl: bool,
    ) -> Vec<UnshapedTextRun<'text>> {
        // Sanderling: Servo drew Hebrew and Arabic text from left to right.
        let is_plain = !is_rtl && text.chars().all(|character| character < '\u{590}');
        if is_plain {
            return self.build_unshaped_text_runs_of_one_direction(
                font_context,
                text,
                font_group,
                false,
            );
        }
        let level = if is_rtl { Level::rtl() } else { Level::ltr() };
        let info = BidiInfo::new(text, Some(level));
        let mut runs = Vec::new();
        for paragraph in &info.paragraphs {
            let (levels, ranges) = info.visual_runs(paragraph, paragraph.range.clone());
            for range in ranges {
                let is_rtl = levels[range.start].is_rtl();
                let mut part = self.build_unshaped_text_runs_of_one_direction(
                    font_context,
                    &text[range],
                    font_group,
                    is_rtl,
                );
                if is_rtl {
                    part.reverse();
                }
                runs.append(&mut part);
            }
        }
        runs
    }

    fn build_unshaped_text_runs_of_one_direction<'text>(
        &self,
        font_context: &FontContext,
        text: &'text str,
        font_group: &FontGroup,
        is_rtl: bool,
    ) -> Vec<UnshapedTextRun<'text>> {
        let mut runs = Vec::new();
        let language = self.font_style()._x_lang.0.clone();
        let language_for_fallback = LanguageIdentifier::try_from_locale_bytes(language.as_bytes())
            .unwrap_or(LanguageIdentifier::UNKNOWN)
            .language;
        let mut current_text_run = UnshapedTextRun::new(language.clone(), is_rtl);
        let mut current_text_run_start_index = 0;

        // Variation Selectors (U+FE00–U+FE0F) and Variation Selectors Supplement (U+E0100–U+E01EF)
        // are used to select specific glyph variants (e.g., text vs. emoji presentation).
        // They must be attached to the preceding base character and do not start new runs.
        // - VS1–VS16 (U+FE00..U+FE0F) in the Variation Selectors block.
        // - VS17–VS256 (U+E0100..U+E01EF) in the Variation Selectors Supplement block.
        fn is_variation_selector(c: char) -> bool {
            matches!(c as u32, 0xFE00..=0xFE0F | 0xE0100..=0xE01EF)
        }

        for (index, character) in text.char_indices() {
            let next_char = text[index + character.len_utf8()..].chars().next();
            let script = Script::from(character);
            let font = font_group.find_by_codepoint(
                font_context,
                character,
                next_char,
                language_for_fallback,
            );
            if !is_variation_selector(character) &&
                !current_text_run.script_and_font_compatible(script, &font)
            {
                let previous_text_run = std::mem::replace(
                    &mut current_text_run,
                    UnshapedTextRun {
                        font: font.clone(),
                        script,
                        string: Default::default(),
                        language: language.clone(),
                        is_rtl,
                    },
                );
                current_text_run_start_index = index;
                if !previous_text_run.string.is_empty() && previous_text_run.font.is_some() {
                    runs.push(previous_text_run);
                }
            }

            current_text_run.string =
                &text[current_text_run_start_index..index + character.len_utf8()];
        }

        if !current_text_run.string.is_empty() && current_text_run.font.is_some() {
            runs.push(current_text_run);
        }
        runs
    }

    /// Find the *anchor_point* for the given parameters of a line of text.
    /// See <https://html.spec.whatwg.org/multipage/#text-preparation-algorithm>.
    fn find_anchor_point_for_line_of_text(
        &self,
        origin: Point2D<f64>,
        font: &FontRef,
        width: f64,
        is_rtl: bool,
    ) -> Point2D<f64> {
        let metrics = font.metrics();
        let text_align = match self.text_align() {
            CanvasTextAlign::Start if is_rtl => CanvasTextAlign::Right,
            CanvasTextAlign::Start => CanvasTextAlign::Left,
            CanvasTextAlign::End if is_rtl => CanvasTextAlign::Left,
            CanvasTextAlign::End => CanvasTextAlign::Right,
            text_align => text_align,
        };
        let anchor_x = match text_align {
            CanvasTextAlign::Center => -width / 2.,
            CanvasTextAlign::Right => -width,
            _ => 0.,
        };

        let ascent = metrics.ascent.to_f64_px();
        let descent = metrics.descent.to_f64_px();
        let anchor_y = match self.text_baseline() {
            CanvasTextBaseline::Top => ascent,
            CanvasTextBaseline::Hanging => baselines_of(font).hanging_baseline as f64,
            CanvasTextBaseline::Ideographic => baselines_of(font).ideographic_baseline as f64,
            CanvasTextBaseline::Middle => (ascent - descent) / 2.,
            CanvasTextBaseline::Alphabetic => 0.,
            CanvasTextBaseline::Bottom => -descent,
        };

        origin + Vector2D::new(anchor_x, anchor_y)
    }
}

fn baselines_of(font: &FontRef) -> FontBaseline {
    font.baseline().unwrap_or_else(|| {
        let metrics = font.metrics();
        FontBaseline {
            hanging_baseline: (metrics.ascent.to_f64_px() * HANGING_BASELINE_DEFAULT) as f32,
            ideographic_baseline: (-metrics.descent.to_f64_px() * IDEOGRAPHIC_BASELINE_DEFAULT)
                as f32,
            alphabetic_baseline: 0.,
        }
    })
}

impl Drop for CanvasState {
    fn drop(&mut self) {
        // Discard buffered commands before closing the canvas.
        self.buffered_sender.discard();
        if let Err(err) = self.buffered_sender.send_immediate(CanvasCommand::Destroy) {
            warn!("Could not close canvas: {}", err)
        }
    }
}

struct UnshapedTextRun<'a> {
    font: Option<FontRef>,
    script: Script,
    string: &'a str,
    language: Atom,
    is_rtl: bool,
}

impl UnshapedTextRun<'_> {
    fn new(language: Atom, is_rtl: bool) -> Self {
        Self {
            font: Default::default(),
            script: Default::default(),
            string: Default::default(),
            language,
            is_rtl,
        }
    }

    fn script_and_font_compatible(&self, script: Script, other_font: &Option<FontRef>) -> bool {
        if self.script != script {
            return false;
        }

        match (&self.font, other_font) {
            (Some(font_a), Some(font_b)) => *font_a.identifier() == *font_b.identifier(),
            (None, None) => true,
            _ => false,
        }
    }

    fn into_shaped_text_run(
        self,
        previous_advance: f32,
        spacings: TextSpacings,
    ) -> Option<TextRun> {
        debug_assert!(!self.string.is_empty() && self.font.is_some());
        let font = self.font?;

        let mut flags = ShapingFlags::empty();
        flags.set(
            ShapingFlags::DISABLE_KERNING_SHAPING_FLAG,
            !spacings.has_kerning,
        );
        flags.set(ShapingFlags::RTL_FLAG, self.is_rtl);
        let options = ShapingOptions {
            letter_spacing: spacings.letters,
            word_spacing: spacings.words,
            script: self.script,
            language: self.language,
            language_override: None,
            flags,
            ligatures: FontVariantLigatures::NORMAL,
            numeric: FontVariantNumeric::NORMAL,
            east_asian: FontVariantEastAsian::NORMAL,
            feature_settings: FontFeatureSettings::normal(),
            position: FontVariantPosition::Normal,
            alternates: Default::default(),
        };

        let glyphs = font.shape_text(self.string, &options);

        let mut advance = 0.0;
        let mut bounds = None;
        let glyphs_and_positions = glyphs
            .glyphs()
            .map(|glyph| {
                let glyph_offset = glyph.offset().unwrap_or(Point2D::zero());
                let glyph_and_position = GlyphAndPosition {
                    id: glyph.id(),
                    point: Point2D::new(
                        previous_advance + advance + glyph_offset.x.to_f32_px(),
                        glyph_offset.y.to_f32_px(),
                    ),
                };

                let glyph_bounds = font
                    .typographic_bounds(glyph.id())
                    .translate(Vector2D::new(
                        advance + previous_advance + glyph_offset.x.to_f32_px(),
                        -glyph_offset.y.to_f32_px(),
                    ));
                bounds = Some(bounds.get_or_insert(glyph_bounds).union(&glyph_bounds));

                advance += glyph.advance().to_f32_px();

                glyph_and_position
            })
            .collect();

        let identifier = font.identifier();
        let font_data = match &*identifier {
            FontIdentifier::Local(_) => None,
            FontIdentifier::Web(_) | FontIdentifier::ArrayBuffer(_) => {
                Some(font.font_data_and_index().ok()?)
            },
        }
        .cloned();
        let canvas_font = CanvasFont {
            identifier: identifier.to_owned(),
            data: font_data,
        };

        Some(TextRun {
            font: canvas_font,
            pt_size: font.descriptor.pt_size.to_f32_px(),
            glyphs_and_positions,
            advance,
            bounds: bounds.unwrap_or_default().cast(),
        })
    }
}

/// <https://drafts.csswg.org/css-color/#parse-a-css-color-value>
pub(super) fn parse_color(
    cx: &mut JSContext,
    canvas: Option<&HTMLCanvasElement>,
    string: &DOMString,
) -> Result<AbsoluteColor, ()> {
    let string = string.str();
    let mut parser = Parser::new(&string);
    let context = parser_context_for_anonymous_content(
        CssRuleType::Style,
        ParsingMode::DEFAULT,
        &ANONYMOUS_CONTENT_URL_DATA,
    );

    // Step 1. Parse input as a <color>. If the result is failure, return failure;
    // otherwise, let color be the result.
    Color::parse_and_compute(&context, &mut parser, None).map(|color| {
        // Step 2. Let used color be the result of resolving color to a used color.
        // If the value of other properties on the element a <color> is on is required to do the
        // resolution (such as resolving a currentcolor or system color), use element if it was
        // passed, or the initial values of the properties if not.
        //
        // Fast path: if the parsed color is already absolute we can return immediately.
        if let ComputedColor::Absolute(color) = color {
            return color;
        }

        // TODO: https://github.com/whatwg/html/issues/1099
        // Reconsider how to calculate currentColor in a display:none canvas

        // TODO: will need to check that the context bitmap mode is fixed
        // once we implement CanvasProxy
        let current_color = match canvas {
            // https://drafts.css-houdini.org/css-paint-api/#2d-rendering-context
            // Whenever "currentColor" is used as a color in the PaintRenderingContext2D API,
            // it is treated as opaque black.
            None => AbsoluteColor::BLACK,
            Some(canvas) => {
                let canvas_element = canvas.upcast::<Element>();
                match canvas_element.style(cx) {
                    Some(ref s) if canvas_element.has_css_layout_box_deprecated(cx) => {
                        s.get_inherited_text().color
                    },
                    _ => AbsoluteColor::BLACK,
                }
            },
        };

        color.resolve_to_absolute(&current_color)
    })
}

// Used by drawImage to determine if a source or destination rectangle is valid
// Origin coordinates and size cannot be negative. Size has to be greater than zero
pub(super) fn is_rect_valid(rect: Rect<f64>) -> bool {
    rect.size.width > 0.0 && rect.size.height > 0.0
}

/// <https://html.spec.whatwg.org/multipage/#serialisation-of-a-color>
pub(super) fn serialize<W>(color: &AbsoluteColor, dest: &mut W) -> fmt::Result
where
    W: fmt::Write,
{
    let srgb = match color.color_space {
        ColorSpace::Srgb if color.flags.contains(ColorFlags::IS_LEGACY_SRGB) => *color,
        ColorSpace::Hsl | ColorSpace::Hwb => color.into_srgb_legacy(),
        _ => return color.to_css(&mut CssWriter::new(dest)),
    };
    debug_assert!(srgb.flags.contains(ColorFlags::IS_LEGACY_SRGB));
    let red = clamp_unit_f32(srgb.components.0);
    let green = clamp_unit_f32(srgb.components.1);
    let blue = clamp_unit_f32(srgb.components.2);
    let alpha = srgb.alpha;
    if alpha == 1.0 {
        write!(
            dest,
            "#{:x}{:x}{:x}{:x}{:x}{:x}",
            red >> 4,
            red & 0xF,
            green >> 4,
            green & 0xF,
            blue >> 4,
            blue & 0xF
        )
    } else {
        write!(dest, "rgba({}, {}, {}, {})", red, green, blue, alpha)
    }
}

pub(super) fn adjust_size_sign(
    mut origin: Point2D<i32>,
    mut size: Size2D<i32>,
) -> (Point2D<i32>, Size2D<u32>) {
    if size.width < 0 {
        size.width = -size.width;
        origin.x = origin.x.saturating_sub(size.width);
    }
    if size.height < 0 {
        size.height = -size.height;
        origin.y = origin.y.saturating_sub(size.height);
    }
    (origin, size.to_u32())
}

fn serialize_font<W>(style: &Font, dest: &mut W) -> fmt::Result
where
    W: fmt::Write,
{
    if style.font_style == FontStyle::ITALIC {
        write!(dest, "{} ", style.font_style.to_css_string())?;
    }
    if style.font_weight != computed_font::FontWeight::NORMAL {
        write!(dest, "{} ", style.font_weight.to_css_string())?;
    }
    if style.font_variant_caps == FontVariantCaps::SmallCaps {
        write!(dest, "{} ", style.font_variant_caps.to_css_string())?;
    }
    write!(
        dest,
        "{} {}",
        style.font_size.to_css_string(),
        style.font_family.to_css_string()
    )
}

fn adjust_canvas_size(size: Size2D<u64>) -> Size2D<u64> {
    // Firefox limits width/height to 32767 pixels and Chromium to 65535 pixels,
    // but slows down dramatically before it reaches that limit.
    // We limit by area instead, giving us larger maximum dimensions,
    // in exchange for a smaller maximum canvas size.
    const MAX_CANVAS_AREA: u64 = 32768 * 8192;
    // Max width/height to 65535 in CSS pixels.
    const MAX_CANVAS_SIZE: u64 = 65535;

    if !size.is_empty() &&
        size.greater_than(Size2D::new(MAX_CANVAS_SIZE, MAX_CANVAS_SIZE))
            .none() &&
        size.area() < MAX_CANVAS_AREA
    {
        size
    } else {
        Size2D::zero()
    }
}

impl Convert<FillRule> for CanvasFillRule {
    fn convert(self) -> FillRule {
        match self {
            CanvasFillRule::Nonzero => FillRule::Nonzero,
            CanvasFillRule::Evenodd => FillRule::Evenodd,
        }
    }
}

fn replace_ascii_whitespace(text: &str) -> String {
    text.chars()
        // It takes no space.
        .filter(|c| *c != '\0')
        .map(|c| match c {
            ' ' | '\t' | '\n' | '\r' | '\x0C' => '\x20',
            _ => c,
        })
        .collect()
}

/// Added for Sanderling: reads a value of the property `filter`. Lengths have no style to refer to.
fn parse_filters(text: &str) -> Option<Vec<CanvasFilter>> {
    let context = parser_context_for_anonymous_content(
        CssRuleType::Style,
        ParsingMode::DEFAULT,
        &ANONYMOUS_CONTENT_URL_DATA,
    );
    let filters = Parser::new(text)
        .parse_entirely(|parser| filter::parse(&context, parser))
        .ok()?;
    let mut result = Vec::new();
    for filter in filters.0.iter() {
        let matrix = match filter.to_computed_value_without_context().ok()? {
            Filter::Blur(radius) => {
                result.push(CanvasFilter::Blur(radius.px() as f64));
                continue;
            },
            Filter::DropShadow(shadow) => {
                result.push(CanvasFilter::DropShadow {
                    offset_x: shadow.horizontal.px() as f64,
                    offset_y: shadow.vertical.px() as f64,
                    deviation: shadow.blur.px() as f64,
                    color: shadow.color.resolve_to_absolute(&AbsoluteColor::BLACK),
                });
                continue;
            },
            // TODO: Support the filters of SVG.
            Filter::Url(_) => continue,
            Filter::Brightness(amount) => scale_colors(amount.0, 0.),
            Filter::Contrast(amount) => scale_colors(amount.0, 0.5 - 0.5 * amount.0),
            Filter::Invert(amount) => scale_colors(1. - 2. * amount.0, amount.0),
            Filter::Opacity(amount) => {
                let mut matrix = scale_colors(1., 0.);
                matrix[18] = amount.0;
                matrix
            },
            Filter::Grayscale(amount) => {
                let rest = 1. - amount.0;
                mix_colors([
                    [0.2126 + 0.7874 * rest, 0.7152 - 0.7152 * rest, 0.0722 - 0.0722 * rest],
                    [0.2126 - 0.2126 * rest, 0.7152 + 0.2848 * rest, 0.0722 - 0.0722 * rest],
                    [0.2126 - 0.2126 * rest, 0.7152 - 0.7152 * rest, 0.0722 + 0.9278 * rest],
                ])
            },
            Filter::Sepia(amount) => {
                let rest = 1. - amount.0;
                mix_colors([
                    [0.393 + 0.607 * rest, 0.769 - 0.769 * rest, 0.189 - 0.189 * rest],
                    [0.349 - 0.349 * rest, 0.686 + 0.314 * rest, 0.168 - 0.168 * rest],
                    [0.272 - 0.272 * rest, 0.534 - 0.534 * rest, 0.131 + 0.869 * rest],
                ])
            },
            Filter::Saturate(amount) => {
                let amount = amount.0;
                mix_colors([
                    [0.213 + 0.787 * amount, 0.715 - 0.715 * amount, 0.072 - 0.072 * amount],
                    [0.213 - 0.213 * amount, 0.715 + 0.285 * amount, 0.072 - 0.072 * amount],
                    [0.213 - 0.213 * amount, 0.715 - 0.715 * amount, 0.072 + 0.928 * amount],
                ])
            },
            Filter::HueRotate(angle) => {
                let (sin, cos) = angle.radians().sin_cos();
                mix_colors([
                    [
                        0.213 + cos * 0.787 - sin * 0.213,
                        0.715 - cos * 0.715 - sin * 0.715,
                        0.072 - cos * 0.072 + sin * 0.928,
                    ],
                    [
                        0.213 - cos * 0.213 + sin * 0.143,
                        0.715 + cos * 0.285 + sin * 0.140,
                        0.072 - cos * 0.072 - sin * 0.283,
                    ],
                    [
                        0.213 - cos * 0.213 - sin * 0.787,
                        0.715 - cos * 0.715 + sin * 0.715,
                        0.072 + cos * 0.928 + sin * 0.072,
                    ],
                ])
            },
        };
        result.push(CanvasFilter::Colors(matrix));
    }
    Some(result)
}

/// The matrix that multiplies each color with a number and adds another.
fn scale_colors(factor: f32, added: f32) -> [f32; 20] {
    let mut matrix = mix_colors([[factor, 0., 0.], [0., factor, 0.], [0., 0., factor]]);
    matrix[4] = added;
    matrix[9] = added;
    matrix[14] = added;
    matrix
}

fn mix_colors(rows: [[f32; 3]; 3]) -> [f32; 20] {
    let mut matrix = [0.; 20];
    for (index, row) in rows.iter().enumerate() {
        matrix[index * 5..index * 5 + 3].copy_from_slice(row);
    }
    matrix[18] = 1.;
    matrix
}

/// Same as stylo's private LARGER_FONT_SIZE_RATIO (style/values/specified/font.rs),
/// the ratio Firefox and Chrome use for larger/smaller.
const LARGER_FONT_SIZE_RATIO: f32 = 1.2;

/// Resolves the font to use for a offscreen canvas given a font string.
/// <https://html.spec.whatwg.org/multipage/#dom-context-2d-font>
fn resolve_offscreen_font(base_url: ServoUrl, font: &str) -> Option<ServoArc<Font>> {
    let urlextradata = base_url.into_url().into();

    // In an offscreen canvas we have no document or quirks mode
    let parser_context = parser_context_for_anonymous_content(
        CssRuleType::FontFace,
        ParsingMode::DEFAULT,
        &urlextradata,
    );
    let mut parser = Parser::new(font);
    let Ok(font_shorthand) =
        parser.parse_entirely(|parser| font::parse_value(&parser_context, parser))
    else {
        // This also covers cases like 'inherit' and 'initial' that the spec
        // explicitly declares are not supported.
        return None;
    };

    let font_families = match font_shorthand.font_family {
        specified_font::FontFamily::Values(family_list) => family_list,
        specified_font::FontFamily::System(_) => return None,
    };

    let mut font = Font::initial_values();

    // Monospace has a different default of 13px not 16px.
    let font_generic = font_families.single_generic();

    font.set_font_family(computed_font::FontFamily {
        families: font_families,
        is_system_font: false,
        is_initial: false,
    });
    font.set_font_size(calculate_derived_offscreen_font_size(
        font_shorthand.font_size,
        font_generic,
    )?);

    font.set_font_weight(match font_shorthand.font_weight {
        specified_font::FontWeight::Absolute(w) => w.compute()?,
        specified_font::FontWeight::Bolder => computed_font::FontWeight::NORMAL.bolder(),
        specified_font::FontWeight::Lighter => computed_font::FontWeight::NORMAL.lighter(),
        specified_font::FontWeight::System(_) => return None,
    });

    font.set_font_style(match font_shorthand.font_style {
        specified_font::FontStyle::Specified(font_style) => match font_style {
            style::values::generics::font::FontStyle::Oblique(angle) => {
                computed_font::FontStyle::oblique(angle.degrees()?)
            },
            style::values::generics::font::FontStyle::Italic => computed_font::FontStyle::ITALIC,
        },
        specified_font::FontStyle::System(_) => return None,
    });

    font.set_font_width(match font_shorthand.font_width {
        specified_font::FontWidth::Width(non_negative) => {
            computed_font::FontWidth::from_percentage(non_negative.0.resolve()?)
        },
        specified_font::FontWidth::Keyword(font_width_keyword) => font_width_keyword.compute(),
        specified_font::FontWidth::System(_) => return None,
    });

    font.set_font_variant_caps(font_shorthand.font_variant_caps);

    Some(ServoArc::new(font))
}

/// Calculates a font size for an offscreen canvas (respecting `smaller` and
/// `larger` keywords, percentages, `em`, `ex`, `ch`, `ic`).
fn calculate_derived_offscreen_font_size(
    specified: specified_font::FontSize,
    generic: Option<GenericFontFamily>,
) -> Option<computed_font::FontSize> {
    // Font size base for source objects that are not being rendered is 10px,
    // but still use the pref for generic fonts and keywords.
    let relative_base = CSSPixelLength::new(CanvasContextState::DEFAULT_FONT_SIZE_PX);
    // Imitates LayoutFontMetricsProvider::base_size_for_generic as we don't
    // have a way to get that here (cleanly)
    let medium_size = CSSPixelLength::new(match generic {
        Some(GenericFontFamily::Monospace) => pref!(fonts_default_monospace_size) as f32,
        _ => pref!(fonts_default_size) as f32,
    })
    .max(CSSPixelLength::new(0.0));

    let (size, keyword_info) = match specified {
        specified_font::FontSize::Keyword(info) => {
            let size = info
                .kw
                .to_length_without_context(QuirksMode::NoQuirks, medium_size);

            (size.0, Some(info))
        },
        specified_font::FontSize::Larger => (relative_base * LARGER_FONT_SIZE_RATIO, None),
        specified_font::FontSize::Smaller => (relative_base / LARGER_FONT_SIZE_RATIO, None),
        specified_font::FontSize::Length(length_percentage) => {
            // Calculate either based on percentage or fixed unit.
            let computed_size = length_percentage
                .compute_without_context()
                .map(|lp| lp.resolve(relative_base))
                .or_else(|| {
                    let LengthPercentage::Length(no_calc_length) = length_percentage else {
                        return None;
                    };

                    let unit = no_calc_length.length_unit();
                    let value = no_calc_length.unitless_value();

                    let computed_value = match unit {
                        LengthUnit::Em | LengthUnit::Rem => relative_base * value,
                        // For ex, ch, ic, either sane defaults according to the
                        // spec, when it is 'impossible or impractical' to calculate,
                        // or defaults taken from Chromium.
                        // https://drafts.csswg.org/css-values-4/#font-relative-lengths
                        LengthUnit::Ex | LengthUnit::Ch | LengthUnit::Rex | LengthUnit::Rch => {
                            relative_base * value * 0.5
                        },
                        LengthUnit::Ic | LengthUnit::Ric => relative_base * value,

                        // Follows Chromium behaviour of resolving vw/vh units
                        // as 0.
                        _ if unit.is_viewport_percentage() => CSSPixelLength::zero(),
                        // TODO: Other units are not yet handled in offscreen
                        // canvases.
                        _ => return None,
                    };

                    Some(computed_value)
                })?;

            (computed_size, None)
        },
        specified_font::FontSize::System(_) => return None,
    };

    let size = NonNegativeLength::new(size.px());
    Some(computed_font::FontSize {
        computed_size: size,
        used_size: size,
        keyword_info: keyword_info.unwrap_or_else(KeywordInfo::none),
    })
}

#[cfg(test)]
mod tests {
    use app_units::Au;

    use super::TextSpacing;

    #[test]
    fn spacing_is_read_and_written() {
        for (text, written, pixels) in [
            ("3px", "3px", 3.),
            ("-1.5PX", "-1.5px", -1.5),
            (" 0.5em ", "0.5em", 10.),
            ("2rem", "2rem", 32.),
            ("0", "0px", 0.),
        ] {
            let spacing = TextSpacing::parse(text).unwrap();
            assert_eq!(spacing.write(), written);
            assert_eq!(spacing.to_au(Au::from_px(20)), Au::from_f32_px(pixels));
        }
        for wrong in ["", "3", "px", "infpx", "1px 2px", "10%"] {
            assert_eq!(TextSpacing::parse(wrong), None, "{wrong}");
        }
    }
}
