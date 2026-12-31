/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: Blink/WebKit-style zero-`cssparser` fast CSSOM property value parser and
//! zero-allocation static declaration serializer for hot `element.style.*` mutations/reads.
//!
//! Any unrecognized, invalid, or complex syntax (`!important`, `var(`, `calc(`, `env(`,
//! escapes, comments, multi-value shorthands, etc.) returns `FastParseResult::Fallback`
//! so Stylo's full `cssparser` path handles 100% of edge cases and CSS error reporting.

use smallvec::{SmallVec, smallvec};
use style::OwnedSlice;
use style::color::AbsoluteColor;
use style::context::QuirksMode;
use style::properties::{CSSWideKeyword, LonghandId, PropertyDeclaration, PropertyId, ShorthandId};
use style::values::computed::ToComputedValue;
use style::values::generics::NonNegative;
use style::values::generics::length::{
    GenericLengthPercentageOrNormal, GenericMargin, GenericMaxSize, GenericSize,
};
use style::values::generics::position::{GenericInset, GenericZIndex};
use style::values::generics::svg::{
    GenericSVGPaint, GenericSVGPaintFallback, GenericSVGPaintKind,
};
use style::values::generics::transform::{GenericTransform, GenericTransformOperation};
use style::values::specified::align::AlignFlags;
use style::values::specified::angle::{Angle, AngleUnit, NoCalcAngle};
use style::values::specified::color::Absolute as SpecifiedAbsoluteColor;
use style::values::specified::font::{AbsoluteFontWeight, MAX_FONT_WEIGHT, MIN_FONT_WEIGHT};
use style::values::specified::percentage::NoCalcPercentage;
use style::values::specified::transform::TransformOperation;
use style::values::specified::ui::CursorKind;
use style::values::specified::{
    BorderCornerRadius, BorderSideWidth, BoxSizing, Color, ColorPropertyValue, ContentDistribution,
    Cursor, Display, FlexDirection, Float, FontSize, FontWeight, Inset, Integer, ItemPlacement,
    Length, LengthPercentage, LengthUnit, Margin, MaxSize, NoCalcLength, NonNegativeNumber, Number,
    Opacity, Overflow, PointerEvents, PositionProperty, SVGPaint, Size, TextAlign,
    TextAlignKeyword, TextWrapMode, Transform, UserSelect, Visibility, WhiteSpaceCollapse,
};

/// Result of attempting to fast-parse a CSSOM property value without `cssparser`.
pub(crate) enum FastParseResult {
    /// Parsed into a single longhand declaration.
    Matched(PropertyDeclaration),
    /// Parsed into multiple longhand declarations (e.g. a 1-value shorthand).
    MatchedMultiple(SmallVec<[PropertyDeclaration; 4]>),
    /// Complex, unrecognized, or invalid value — fall back to Stylo's full parser.
    Fallback,
}

#[inline]
fn is_css_whitespace(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0c')
}

/// Trim CSS whitespace (`U+0020`, `U+0009`, `U+000A`, `U+000C`, `U+000D`).
/// Note: deliberately does NOT trim `U+000B` (vertical tab), which is not CSS whitespace.
#[inline]
fn trim_css_whitespace(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut start = 0;
    while start < bytes.len() && is_css_whitespace(bytes[start]) {
        start += 1;
    }
    let mut end = bytes.len();
    while end > start && is_css_whitespace(bytes[end - 1]) {
        end -= 1;
    }
    &s[start..end]
}

/// Attempt to parse `raw_value` for `id` without allocating a `cssparser::Parser`,
/// `ParserContext`, `UrlExtraData`, or `SourcePropertyDeclaration`.
pub(crate) fn try_parse_fast_property(
    id: &PropertyId,
    raw_value: &str,
    quirks_mode: QuirksMode,
) -> FastParseResult {
    let value = trim_css_whitespace(raw_value);
    let bytes = value.as_bytes();
    if bytes.is_empty() {
        return FastParseResult::Fallback;
    }

    // Reject anything with comments, escapes, `!important`, quotes, braces, semicolons,
    // NULs, or non-ASCII bytes in one tight scan.
    let mut has_paren = false;
    let mut has_whitespace = false;
    for &b in bytes {
        if b >= 0x80 ||
            matches!(
                b,
                b'!' | b'\\' | b'/' | b';' | b'{' | b'}' | b'"' | b'\'' | b'\0'
            )
        {
            return FastParseResult::Fallback;
        }
        if b == b'(' || b == b')' {
            has_paren = true;
        } else if is_css_whitespace(b) {
            has_whitespace = true;
        }
    }

    let PropertyId::NonCustom(non_custom_id) = *id else {
        return FastParseResult::Fallback;
    };

    match non_custom_id.longhand_or_shorthand() {
        Ok(longhand_id) => try_parse_fast_longhand(
            longhand_id,
            value,
            quirks_mode,
            has_paren,
            has_whitespace,
        ),
        Err(shorthand_id) => {
            if has_paren || has_whitespace {
                return FastParseResult::Fallback;
            }
            try_parse_fast_shorthand(shorthand_id, value, quirks_mode)
        },
    }
}

#[inline]
fn try_parse_css_wide_keyword(value: &str) -> Option<CSSWideKeyword> {
    let first = *value.as_bytes().first()?;
    if !matches!(first, b'i' | b'I' | b'u' | b'U' | b'r' | b'R') {
        return None;
    }
    if value.eq_ignore_ascii_case("initial") {
        Some(CSSWideKeyword::Initial)
    } else if value.eq_ignore_ascii_case("inherit") {
        Some(CSSWideKeyword::Inherit)
    } else if value.eq_ignore_ascii_case("unset") {
        Some(CSSWideKeyword::Unset)
    } else if value.eq_ignore_ascii_case("revert") {
        Some(CSSWideKeyword::Revert)
    } else if value.eq_ignore_ascii_case("revert-layer") {
        Some(CSSWideKeyword::RevertLayer)
    } else {
        None
    }
}

fn try_parse_fast_longhand(
    id: LonghandId,
    value: &str,
    quirks_mode: QuirksMode,
    has_paren: bool,
    has_whitespace: bool,
) -> FastParseResult {
    // Handle CSS-wide keywords for any enabled single-token longhand.
    if !has_paren && !has_whitespace {
        if let Some(kw) = try_parse_css_wide_keyword(value) {
            return FastParseResult::Matched(PropertyDeclaration::css_wide_keyword(id, kw));
        }
    }

    // Only colors (`rgb`/`rgba`) and `transform` can legitimately contain parentheses or
    // internal whitespace in our fast parser.
    if has_paren || has_whitespace {
        let decl = match id {
            LonghandId::Color => parse_color(value).map(|c| PropertyDeclaration::Color(ColorPropertyValue(c))),
            LonghandId::BackgroundColor => parse_color(value).map(PropertyDeclaration::BackgroundColor),
            LonghandId::BorderTopColor => parse_color(value).map(PropertyDeclaration::BorderTopColor),
            LonghandId::BorderRightColor => parse_color(value).map(PropertyDeclaration::BorderRightColor),
            LonghandId::BorderBottomColor => parse_color(value).map(PropertyDeclaration::BorderBottomColor),
            LonghandId::BorderLeftColor => parse_color(value).map(PropertyDeclaration::BorderLeftColor),
            LonghandId::Fill => parse_svg_paint(value).map(|p| PropertyDeclaration::Fill(Box::new(p))),
            LonghandId::Stroke => parse_svg_paint(value).map(|p| PropertyDeclaration::Stroke(Box::new(p))),
            LonghandId::Transform => parse_transform(value).map(PropertyDeclaration::Transform),
            _ => None,
        };
        return match decl {
            Some(d) => FastParseResult::Matched(d),
            None => FastParseResult::Fallback,
        };
    }

    let decl = match id {
        // --- Keywords ---
        LonghandId::Display => parse_display(value).map(PropertyDeclaration::Display),
        LonghandId::Position => parse_position(value).map(PropertyDeclaration::Position),
        LonghandId::Visibility => parse_visibility(value).map(PropertyDeclaration::Visibility),
        LonghandId::OverflowX => parse_overflow(value).map(PropertyDeclaration::OverflowX),
        LonghandId::OverflowY => parse_overflow(value).map(PropertyDeclaration::OverflowY),
        LonghandId::PointerEvents => parse_pointer_events(value).map(PropertyDeclaration::PointerEvents),
        LonghandId::BoxSizing => parse_box_sizing(value).map(PropertyDeclaration::BoxSizing),
        LonghandId::Float => parse_float(value).map(PropertyDeclaration::Float),
        LonghandId::FlexDirection => parse_flex_direction(value).map(PropertyDeclaration::FlexDirection),
        LonghandId::JustifyContent => parse_justify_content(value).map(PropertyDeclaration::JustifyContent),
        LonghandId::AlignItems => parse_align_items(value).map(PropertyDeclaration::AlignItems),
        LonghandId::TextAlign => parse_text_align(value).map(PropertyDeclaration::TextAlign),
        LonghandId::WhiteSpaceCollapse => {
            parse_white_space_collapse(value).map(PropertyDeclaration::WhiteSpaceCollapse)
        },
        LonghandId::TextWrapMode => parse_text_wrap_mode(value).map(PropertyDeclaration::TextWrapMode),
        LonghandId::Cursor => parse_cursor(value).map(PropertyDeclaration::Cursor),
        LonghandId::UserSelect => parse_user_select(value).map(PropertyDeclaration::UserSelect),

        // --- Lengths & Sizes ---
        LonghandId::Left => parse_inset(value, quirks_mode).map(PropertyDeclaration::Left),
        LonghandId::Top => parse_inset(value, quirks_mode).map(PropertyDeclaration::Top),
        LonghandId::Right => parse_inset(value, quirks_mode).map(PropertyDeclaration::Right),
        LonghandId::Bottom => parse_inset(value, quirks_mode).map(PropertyDeclaration::Bottom),
        LonghandId::Width => parse_size(value, quirks_mode).map(PropertyDeclaration::Width),
        LonghandId::Height => parse_size(value, quirks_mode).map(PropertyDeclaration::Height),
        LonghandId::MinWidth => parse_size(value, quirks_mode).map(PropertyDeclaration::MinWidth),
        LonghandId::MinHeight => parse_size(value, quirks_mode).map(PropertyDeclaration::MinHeight),
        LonghandId::MaxWidth => parse_max_size(value, quirks_mode).map(PropertyDeclaration::MaxWidth),
        LonghandId::MaxHeight => parse_max_size(value, quirks_mode).map(PropertyDeclaration::MaxHeight),
        LonghandId::MarginTop => parse_margin(value, quirks_mode).map(PropertyDeclaration::MarginTop),
        LonghandId::MarginRight => parse_margin(value, quirks_mode).map(PropertyDeclaration::MarginRight),
        LonghandId::MarginBottom => parse_margin(value, quirks_mode).map(PropertyDeclaration::MarginBottom),
        LonghandId::MarginLeft => parse_margin(value, quirks_mode).map(PropertyDeclaration::MarginLeft),
        LonghandId::PaddingTop => {
            parse_non_negative_lp(value, true, quirks_mode).map(PropertyDeclaration::PaddingTop)
        },
        LonghandId::PaddingRight => {
            parse_non_negative_lp(value, true, quirks_mode).map(PropertyDeclaration::PaddingRight)
        },
        LonghandId::PaddingBottom => {
            parse_non_negative_lp(value, true, quirks_mode).map(PropertyDeclaration::PaddingBottom)
        },
        LonghandId::PaddingLeft => {
            parse_non_negative_lp(value, true, quirks_mode).map(PropertyDeclaration::PaddingLeft)
        },
        LonghandId::FontSize => parse_font_size(value, quirks_mode).map(PropertyDeclaration::FontSize),
        LonghandId::FontWeight => parse_font_weight(value).map(PropertyDeclaration::FontWeight),
        LonghandId::BorderTopWidth => {
            parse_border_side_width(value, quirks_mode).map(PropertyDeclaration::BorderTopWidth)
        },
        LonghandId::BorderRightWidth => {
            parse_border_side_width(value, quirks_mode).map(PropertyDeclaration::BorderRightWidth)
        },
        LonghandId::BorderBottomWidth => {
            parse_border_side_width(value, quirks_mode).map(PropertyDeclaration::BorderBottomWidth)
        },
        LonghandId::BorderLeftWidth => {
            parse_border_side_width(value, quirks_mode).map(PropertyDeclaration::BorderLeftWidth)
        },
        LonghandId::RowGap => parse_gap(value).map(PropertyDeclaration::RowGap),
        LonghandId::ColumnGap => parse_gap(value).map(PropertyDeclaration::ColumnGap),
        LonghandId::BorderTopLeftRadius => parse_border_corner_radius(value)
            .map(|r| PropertyDeclaration::BorderTopLeftRadius(Box::new(r))),
        LonghandId::BorderTopRightRadius => parse_border_corner_radius(value)
            .map(|r| PropertyDeclaration::BorderTopRightRadius(Box::new(r))),
        LonghandId::BorderBottomRightRadius => parse_border_corner_radius(value)
            .map(|r| PropertyDeclaration::BorderBottomRightRadius(Box::new(r))),
        LonghandId::BorderBottomLeftRadius => parse_border_corner_radius(value)
            .map(|r| PropertyDeclaration::BorderBottomLeftRadius(Box::new(r))),

        // --- Colors ---
        LonghandId::Color => {
            parse_color(value).map(|c| PropertyDeclaration::Color(ColorPropertyValue(c)))
        },
        LonghandId::BackgroundColor => parse_color(value).map(PropertyDeclaration::BackgroundColor),
        LonghandId::BorderTopColor => parse_color(value).map(PropertyDeclaration::BorderTopColor),
        LonghandId::BorderRightColor => {
            parse_color(value).map(PropertyDeclaration::BorderRightColor)
        },
        LonghandId::BorderBottomColor => {
            parse_color(value).map(PropertyDeclaration::BorderBottomColor)
        },
        LonghandId::BorderLeftColor => parse_color(value).map(PropertyDeclaration::BorderLeftColor),
        LonghandId::Fill => parse_svg_paint(value).map(|p| PropertyDeclaration::Fill(Box::new(p))),
        LonghandId::Stroke => {
            parse_svg_paint(value).map(|p| PropertyDeclaration::Stroke(Box::new(p)))
        },

        // --- Numbers / Integers ---
        LonghandId::Opacity => parse_opacity(value).map(PropertyDeclaration::Opacity),
        LonghandId::ZIndex => parse_z_index(value).map(PropertyDeclaration::ZIndex),
        LonghandId::FlexGrow => parse_non_negative_number(value).map(PropertyDeclaration::FlexGrow),
        LonghandId::FlexShrink => {
            parse_non_negative_number(value).map(PropertyDeclaration::FlexShrink)
        },
        LonghandId::Order => parse_css_integer(value).map(|i| PropertyDeclaration::Order(Integer::new(i))),

        // --- Transform (`none` single token) ---
        LonghandId::Transform => {
            if value.eq_ignore_ascii_case("none") {
                Some(PropertyDeclaration::Transform(Transform::none()))
            } else {
                None
            }
        },

        _ => None,
    };

    match decl {
        Some(d) => FastParseResult::Matched(d),
        None => FastParseResult::Fallback,
    }
}

fn try_parse_fast_shorthand(
    id: ShorthandId,
    value: &str,
    quirks_mode: QuirksMode,
) -> FastParseResult {
    // Only single-token (whitespace-free, paren-free) shorthands reach here.
    match id {
        ShorthandId::Margin => {
            if let Some(kw) = try_parse_css_wide_keyword(value) {
                return FastParseResult::MatchedMultiple(smallvec![
                    PropertyDeclaration::css_wide_keyword(LonghandId::MarginTop, kw),
                    PropertyDeclaration::css_wide_keyword(LonghandId::MarginRight, kw),
                    PropertyDeclaration::css_wide_keyword(LonghandId::MarginBottom, kw),
                    PropertyDeclaration::css_wide_keyword(LonghandId::MarginLeft, kw),
                ]);
            }
            let Some(m) = parse_margin(value, quirks_mode) else {
                return FastParseResult::Fallback;
            };
            FastParseResult::MatchedMultiple(smallvec![
                PropertyDeclaration::MarginTop(m.clone()),
                PropertyDeclaration::MarginRight(m.clone()),
                PropertyDeclaration::MarginBottom(m.clone()),
                PropertyDeclaration::MarginLeft(m),
            ])
        },
        ShorthandId::Padding => {
            if let Some(kw) = try_parse_css_wide_keyword(value) {
                return FastParseResult::MatchedMultiple(smallvec![
                    PropertyDeclaration::css_wide_keyword(LonghandId::PaddingTop, kw),
                    PropertyDeclaration::css_wide_keyword(LonghandId::PaddingRight, kw),
                    PropertyDeclaration::css_wide_keyword(LonghandId::PaddingBottom, kw),
                    PropertyDeclaration::css_wide_keyword(LonghandId::PaddingLeft, kw),
                ]);
            }
            let Some(p) = parse_non_negative_lp(value, true, quirks_mode) else {
                return FastParseResult::Fallback;
            };
            FastParseResult::MatchedMultiple(smallvec![
                PropertyDeclaration::PaddingTop(p.clone()),
                PropertyDeclaration::PaddingRight(p.clone()),
                PropertyDeclaration::PaddingBottom(p.clone()),
                PropertyDeclaration::PaddingLeft(p),
            ])
        },
        ShorthandId::Overflow => {
            if let Some(kw) = try_parse_css_wide_keyword(value) {
                return FastParseResult::MatchedMultiple(smallvec![
                    PropertyDeclaration::css_wide_keyword(LonghandId::OverflowX, kw),
                    PropertyDeclaration::css_wide_keyword(LonghandId::OverflowY, kw),
                ]);
            }
            let Some(ov) = parse_overflow(value) else {
                return FastParseResult::Fallback;
            };
            FastParseResult::MatchedMultiple(smallvec![
                PropertyDeclaration::OverflowX(ov),
                PropertyDeclaration::OverflowY(ov),
            ])
        },
        ShorthandId::Gap => {
            if let Some(kw) = try_parse_css_wide_keyword(value) {
                return FastParseResult::MatchedMultiple(smallvec![
                    PropertyDeclaration::css_wide_keyword(LonghandId::RowGap, kw),
                    PropertyDeclaration::css_wide_keyword(LonghandId::ColumnGap, kw),
                ]);
            }
            let Some(g) = parse_gap(value) else {
                return FastParseResult::Fallback;
            };
            FastParseResult::MatchedMultiple(smallvec![
                PropertyDeclaration::RowGap(g.clone()),
                PropertyDeclaration::ColumnGap(g),
            ])
        },
        ShorthandId::WhiteSpace => {
            if let Some(kw) = try_parse_css_wide_keyword(value) {
                return FastParseResult::MatchedMultiple(smallvec![
                    PropertyDeclaration::css_wide_keyword(LonghandId::TextWrapMode, kw),
                    PropertyDeclaration::css_wide_keyword(LonghandId::WhiteSpaceCollapse, kw),
                ]);
            }
            let (wrap, collapse) = if value.eq_ignore_ascii_case("normal") {
                (TextWrapMode::Wrap, WhiteSpaceCollapse::Collapse)
            } else if value.eq_ignore_ascii_case("nowrap") {
                (TextWrapMode::Nowrap, WhiteSpaceCollapse::Collapse)
            } else if value.eq_ignore_ascii_case("pre") {
                (TextWrapMode::Nowrap, WhiteSpaceCollapse::Preserve)
            } else if value.eq_ignore_ascii_case("pre-wrap") {
                (TextWrapMode::Wrap, WhiteSpaceCollapse::Preserve)
            } else if value.eq_ignore_ascii_case("pre-line") {
                (TextWrapMode::Wrap, WhiteSpaceCollapse::PreserveBreaks)
            } else if value.eq_ignore_ascii_case("break-spaces") {
                (TextWrapMode::Wrap, WhiteSpaceCollapse::BreakSpaces)
            } else {
                return FastParseResult::Fallback;
            };
            FastParseResult::MatchedMultiple(smallvec![
                PropertyDeclaration::TextWrapMode(wrap),
                PropertyDeclaration::WhiteSpaceCollapse(collapse),
            ])
        },
        _ => FastParseResult::Fallback,
    }
}

// ============================================================================
// Keyword parsers
// ============================================================================

#[inline]
fn parse_display(s: &str) -> Option<Display> {
    if s.eq_ignore_ascii_case("none") {
        Some(Display::None)
    } else if s.eq_ignore_ascii_case("block") {
        Some(Display::Block)
    } else if s.eq_ignore_ascii_case("inline") {
        Some(Display::Inline)
    } else if s.eq_ignore_ascii_case("inline-block") {
        Some(Display::InlineBlock)
    } else if s.eq_ignore_ascii_case("flex") {
        Some(Display::Flex)
    } else if s.eq_ignore_ascii_case("inline-flex") {
        Some(Display::InlineFlex)
    } else if s.eq_ignore_ascii_case("grid") {
        Some(Display::Grid)
    } else if s.eq_ignore_ascii_case("inline-grid") {
        Some(Display::InlineGrid)
    } else if s.eq_ignore_ascii_case("table") {
        Some(Display::Table)
    } else if s.eq_ignore_ascii_case("inline-table") {
        Some(Display::InlineTable)
    } else if s.eq_ignore_ascii_case("table-row") {
        Some(Display::TableRow)
    } else if s.eq_ignore_ascii_case("table-cell") {
        Some(Display::TableCell)
    } else if s.eq_ignore_ascii_case("contents") {
        Some(Display::Contents)
    } else if s.eq_ignore_ascii_case("flow-root") {
        Some(Display::FlowRoot)
    } else {
        None
    }
}

#[inline]
fn parse_position(s: &str) -> Option<PositionProperty> {
    if s.eq_ignore_ascii_case("static") {
        Some(PositionProperty::Static)
    } else if s.eq_ignore_ascii_case("relative") {
        Some(PositionProperty::Relative)
    } else if s.eq_ignore_ascii_case("absolute") {
        Some(PositionProperty::Absolute)
    } else if s.eq_ignore_ascii_case("fixed") {
        Some(PositionProperty::Fixed)
    } else if s.eq_ignore_ascii_case("sticky") {
        Some(PositionProperty::Sticky)
    } else {
        None
    }
}

#[inline]
fn parse_visibility(s: &str) -> Option<Visibility> {
    if s.eq_ignore_ascii_case("visible") {
        Some(Visibility::Visible)
    } else if s.eq_ignore_ascii_case("hidden") {
        Some(Visibility::Hidden)
    } else if s.eq_ignore_ascii_case("collapse") {
        Some(Visibility::Collapse)
    } else {
        None
    }
}

#[inline]
fn parse_overflow(s: &str) -> Option<Overflow> {
    if s.eq_ignore_ascii_case("visible") {
        Some(Overflow::Visible)
    } else if s.eq_ignore_ascii_case("hidden") {
        Some(Overflow::Hidden)
    } else if s.eq_ignore_ascii_case("clip") {
        Some(Overflow::Clip)
    } else if s.eq_ignore_ascii_case("scroll") {
        Some(Overflow::Scroll)
    } else if s.eq_ignore_ascii_case("auto") || s.eq_ignore_ascii_case("overlay") {
        Some(Overflow::Auto)
    } else {
        None
    }
}

#[inline]
fn parse_pointer_events(s: &str) -> Option<PointerEvents> {
    if s.eq_ignore_ascii_case("auto") {
        Some(PointerEvents::Auto)
    } else if s.eq_ignore_ascii_case("none") {
        Some(PointerEvents::None)
    } else {
        None
    }
}

#[inline]
fn parse_box_sizing(s: &str) -> Option<BoxSizing> {
    if s.eq_ignore_ascii_case("content-box") {
        Some(BoxSizing::ContentBox)
    } else if s.eq_ignore_ascii_case("border-box") {
        Some(BoxSizing::BorderBox)
    } else {
        None
    }
}

#[inline]
fn parse_float(s: &str) -> Option<Float> {
    if s.eq_ignore_ascii_case("none") {
        Some(Float::None)
    } else if s.eq_ignore_ascii_case("left") {
        Some(Float::Left)
    } else if s.eq_ignore_ascii_case("right") {
        Some(Float::Right)
    } else if s.eq_ignore_ascii_case("inline-start") {
        Some(Float::InlineStart)
    } else if s.eq_ignore_ascii_case("inline-end") {
        Some(Float::InlineEnd)
    } else {
        None
    }
}

#[inline]
fn parse_flex_direction(s: &str) -> Option<FlexDirection> {
    if s.eq_ignore_ascii_case("row") {
        Some(FlexDirection::Row)
    } else if s.eq_ignore_ascii_case("row-reverse") {
        Some(FlexDirection::RowReverse)
    } else if s.eq_ignore_ascii_case("column") {
        Some(FlexDirection::Column)
    } else if s.eq_ignore_ascii_case("column-reverse") {
        Some(FlexDirection::ColumnReverse)
    } else {
        None
    }
}

#[inline]
fn parse_justify_content(s: &str) -> Option<ContentDistribution> {
    let flags = if s.eq_ignore_ascii_case("normal") {
        AlignFlags::NORMAL
    } else if s.eq_ignore_ascii_case("center") {
        AlignFlags::CENTER
    } else if s.eq_ignore_ascii_case("flex-start") {
        AlignFlags::FLEX_START
    } else if s.eq_ignore_ascii_case("flex-end") {
        AlignFlags::FLEX_END
    } else if s.eq_ignore_ascii_case("space-between") {
        AlignFlags::SPACE_BETWEEN
    } else if s.eq_ignore_ascii_case("space-around") {
        AlignFlags::SPACE_AROUND
    } else if s.eq_ignore_ascii_case("space-evenly") {
        AlignFlags::SPACE_EVENLY
    } else if s.eq_ignore_ascii_case("start") {
        AlignFlags::START
    } else if s.eq_ignore_ascii_case("end") {
        AlignFlags::END
    } else if s.eq_ignore_ascii_case("left") {
        AlignFlags::LEFT
    } else if s.eq_ignore_ascii_case("right") {
        AlignFlags::RIGHT
    } else if s.eq_ignore_ascii_case("stretch") {
        AlignFlags::STRETCH
    } else {
        return None;
    };
    Some(ContentDistribution::new(flags))
}

#[inline]
fn parse_align_items(s: &str) -> Option<ItemPlacement> {
    let flags = if s.eq_ignore_ascii_case("normal") {
        AlignFlags::NORMAL
    } else if s.eq_ignore_ascii_case("stretch") {
        AlignFlags::STRETCH
    } else if s.eq_ignore_ascii_case("center") {
        AlignFlags::CENTER
    } else if s.eq_ignore_ascii_case("flex-start") {
        AlignFlags::FLEX_START
    } else if s.eq_ignore_ascii_case("flex-end") {
        AlignFlags::FLEX_END
    } else if s.eq_ignore_ascii_case("baseline") {
        AlignFlags::BASELINE
    } else if s.eq_ignore_ascii_case("start") {
        AlignFlags::START
    } else if s.eq_ignore_ascii_case("end") {
        AlignFlags::END
    } else if s.eq_ignore_ascii_case("self-start") {
        AlignFlags::SELF_START
    } else if s.eq_ignore_ascii_case("self-end") {
        AlignFlags::SELF_END
    } else {
        return None;
    };
    Some(ItemPlacement(flags))
}

#[inline]
fn parse_text_align(s: &str) -> Option<TextAlign> {
    let kw = if s.eq_ignore_ascii_case("left") {
        TextAlignKeyword::Left
    } else if s.eq_ignore_ascii_case("right") {
        TextAlignKeyword::Right
    } else if s.eq_ignore_ascii_case("center") {
        TextAlignKeyword::Center
    } else if s.eq_ignore_ascii_case("start") {
        TextAlignKeyword::Start
    } else if s.eq_ignore_ascii_case("end") {
        TextAlignKeyword::End
    } else if s.eq_ignore_ascii_case("justify") {
        TextAlignKeyword::Justify
    } else {
        return None;
    };
    Some(TextAlign::Keyword(kw))
}

#[inline]
fn parse_white_space_collapse(s: &str) -> Option<WhiteSpaceCollapse> {
    if s.eq_ignore_ascii_case("collapse") {
        Some(WhiteSpaceCollapse::Collapse)
    } else if s.eq_ignore_ascii_case("preserve") {
        Some(WhiteSpaceCollapse::Preserve)
    } else if s.eq_ignore_ascii_case("preserve-breaks") {
        Some(WhiteSpaceCollapse::PreserveBreaks)
    } else if s.eq_ignore_ascii_case("break-spaces") {
        Some(WhiteSpaceCollapse::BreakSpaces)
    } else {
        None
    }
}

#[inline]
fn parse_text_wrap_mode(s: &str) -> Option<TextWrapMode> {
    if s.eq_ignore_ascii_case("wrap") {
        Some(TextWrapMode::Wrap)
    } else if s.eq_ignore_ascii_case("nowrap") {
        Some(TextWrapMode::Nowrap)
    } else {
        None
    }
}

#[inline]
fn parse_cursor(s: &str) -> Option<Cursor> {
    let keyword = if s.eq_ignore_ascii_case("auto") {
        CursorKind::Auto
    } else if s.eq_ignore_ascii_case("default") {
        CursorKind::Default
    } else if s.eq_ignore_ascii_case("pointer") {
        CursorKind::Pointer
    } else if s.eq_ignore_ascii_case("text") {
        CursorKind::Text
    } else if s.eq_ignore_ascii_case("move") {
        CursorKind::Move
    } else if s.eq_ignore_ascii_case("not-allowed") {
        CursorKind::NotAllowed
    } else if s.eq_ignore_ascii_case("none") {
        CursorKind::None
    } else if s.eq_ignore_ascii_case("grab") {
        CursorKind::Grab
    } else if s.eq_ignore_ascii_case("grabbing") {
        CursorKind::Grabbing
    } else if s.eq_ignore_ascii_case("wait") {
        CursorKind::Wait
    } else if s.eq_ignore_ascii_case("crosshair") {
        CursorKind::Crosshair
    } else if s.eq_ignore_ascii_case("help") {
        CursorKind::Help
    } else if s.eq_ignore_ascii_case("progress") {
        CursorKind::Progress
    } else if s.eq_ignore_ascii_case("col-resize") {
        CursorKind::ColResize
    } else if s.eq_ignore_ascii_case("row-resize") {
        CursorKind::RowResize
    } else if s.eq_ignore_ascii_case("ew-resize") {
        CursorKind::EwResize
    } else if s.eq_ignore_ascii_case("ns-resize") {
        CursorKind::NsResize
    } else {
        return None;
    };
    Some(Cursor {
        images: Default::default(),
        keyword,
    })
}

#[inline]
fn parse_user_select(s: &str) -> Option<UserSelect> {
    if s.eq_ignore_ascii_case("auto") {
        Some(UserSelect::Auto)
    } else if s.eq_ignore_ascii_case("none") {
        Some(UserSelect::None)
    } else if s.eq_ignore_ascii_case("text") {
        Some(UserSelect::Text)
    } else if s.eq_ignore_ascii_case("all") {
        Some(UserSelect::All)
    } else if s.eq_ignore_ascii_case("contain") {
        Some(UserSelect::Contain)
    } else {
        None
    }
}

// ============================================================================
// CSS Syntax Level 3 numeric & dimension tokenization
// ============================================================================

/// Splits a CSS `<number-token>`, `<percentage-token>`, or `<dimension-token>` into its
/// `(numeric_value, unit_suffix)` following CSS Syntax Level 3 §4.3.3.
///
/// Correctly distinguishes `1em` (`(1.0, "em")`) from `1e2px` (`(100.0, "px")`) and rejects
/// non-CSS forms such as `10.px` or `NaN` or `inf`.
#[inline]
fn parse_css_number_and_unit(s: &str) -> Option<(f32, &str)> {
    let bytes = s.as_bytes();
    let len = bytes.len();
    if len == 0 {
        return None;
    }

    let mut i = 0;
    let negative = match bytes[0] {
        b'-' => {
            i = 1;
            true
        },
        b'+' => {
            i = 1;
            false
        },
        _ => false,
    };

    let mut int_acc: u32 = 0;
    let mut int_digits: usize = 0;
    while i < len && bytes[i].is_ascii_digit() {
        if int_digits < 7 {
            int_acc = int_acc * 10 + (bytes[i] - b'0') as u32;
        }
        int_digits += 1;
        i += 1;
    }

    let mut has_frac = false;
    if i + 1 < len && bytes[i] == b'.' && bytes[i + 1].is_ascii_digit() {
        has_frac = true;
        i += 1;
        while i < len && bytes[i].is_ascii_digit() {
            i += 1;
        }
    }

    if int_digits == 0 && !has_frac {
        return None;
    }

    let mut has_exp = false;
    if i < len && matches!(bytes[i], b'e' | b'E') {
        let exp_digit_pos = if i + 1 < len && matches!(bytes[i + 1], b'+' | b'-') {
            i + 2
        } else {
            i + 1
        };
        if exp_digit_pos < len && bytes[exp_digit_pos].is_ascii_digit() {
            has_exp = true;
            i = exp_digit_pos + 1;
            while i < len && bytes[i].is_ascii_digit() {
                i += 1;
            }
        }
    }

    let val = if !has_frac && !has_exp && int_digits <= 7 {
        // Exact integer <= 9_999_999 fits losslessly in f32's 24-bit mantissa.
        if negative {
            -(int_acc as f32)
        } else {
            int_acc as f32
        }
    } else {
        let parsed = s[..i].parse::<f32>().ok()?;
        if !parsed.is_finite() {
            return None;
        }
        parsed
    };

    Some((val, &s[i..]))
}

#[inline]
fn parse_css_number(s: &str) -> Option<f32> {
    let (val, unit) = parse_css_number_and_unit(s)?;
    if unit.is_empty() { Some(val) } else { None }
}

#[inline]
fn parse_css_integer(s: &str) -> Option<i32> {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let start = if matches!(bytes[0], b'+' | b'-') {
        1
    } else {
        0
    };
    if start >= bytes.len() || !bytes[start..].iter().all(u8::is_ascii_digit) {
        return None;
    }
    s.parse::<i32>().ok()
}

#[inline]
fn parse_length_unit(unit: &str) -> Option<LengthUnit> {
    if unit.eq_ignore_ascii_case("px") {
        Some(LengthUnit::Px)
    } else if unit.eq_ignore_ascii_case("em") {
        Some(LengthUnit::Em)
    } else if unit.eq_ignore_ascii_case("rem") {
        Some(LengthUnit::Rem)
    } else if unit.eq_ignore_ascii_case("vw") {
        Some(LengthUnit::Vw)
    } else if unit.eq_ignore_ascii_case("vh") {
        Some(LengthUnit::Vh)
    } else if unit.eq_ignore_ascii_case("vmin") {
        Some(LengthUnit::Vmin)
    } else if unit.eq_ignore_ascii_case("vmax") {
        Some(LengthUnit::Vmax)
    } else if unit.eq_ignore_ascii_case("pt") {
        Some(LengthUnit::Pt)
    } else if unit.eq_ignore_ascii_case("ch") {
        Some(LengthUnit::Ch)
    } else if unit.eq_ignore_ascii_case("ex") {
        Some(LengthUnit::Ex)
    } else if unit.eq_ignore_ascii_case("cm") {
        Some(LengthUnit::Cm)
    } else if unit.eq_ignore_ascii_case("mm") {
        Some(LengthUnit::Mm)
    } else if unit.eq_ignore_ascii_case("in") {
        Some(LengthUnit::In)
    } else if unit.eq_ignore_ascii_case("pc") {
        Some(LengthUnit::Pc)
    } else {
        None
    }
}

#[inline]
fn parse_length_percentage(
    s: &str,
    non_negative: bool,
    allow_quirks: bool,
    quirks_mode: QuirksMode,
) -> Option<LengthPercentage> {
    let (val, unit) = parse_css_number_and_unit(s)?;
    if non_negative && val < 0.0 {
        return None;
    }
    if unit.is_empty() {
        if val == 0.0 || (allow_quirks && quirks_mode == QuirksMode::Quirks) {
            return Some(LengthPercentage::Length(NoCalcLength::from_px(val)));
        }
        return None;
    }
    if unit == "%" {
        return Some(LengthPercentage::Percentage(NoCalcPercentage::new(
            val / 100.0,
        )));
    }
    let length_unit = parse_length_unit(unit)?;
    Some(LengthPercentage::Length(NoCalcLength::new(
        length_unit,
        val,
    )))
}

#[inline]
fn parse_length_only(s: &str, non_negative: bool) -> Option<Length> {
    let (val, unit) = parse_css_number_and_unit(s)?;
    if non_negative && val < 0.0 {
        return None;
    }
    if unit.is_empty() {
        if val == 0.0 {
            return Some(Length::from_px(val));
        }
        return None;
    }
    let length_unit = parse_length_unit(unit)?;
    Some(Length::new(NoCalcLength::new(length_unit, val)))
}

#[inline]
fn parse_non_negative_lp(
    s: &str,
    allow_quirks: bool,
    quirks_mode: QuirksMode,
) -> Option<NonNegative<LengthPercentage>> {
    parse_length_percentage(s, true, allow_quirks, quirks_mode).map(NonNegative)
}

#[inline]
fn parse_inset(s: &str, quirks_mode: QuirksMode) -> Option<Inset> {
    if s.eq_ignore_ascii_case("auto") {
        return Some(GenericInset::Auto);
    }
    parse_length_percentage(s, false, true, quirks_mode).map(GenericInset::LengthPercentage)
}

#[inline]
fn parse_size(s: &str, quirks_mode: QuirksMode) -> Option<Size> {
    if s.eq_ignore_ascii_case("auto") {
        return Some(GenericSize::Auto);
    }
    if s.eq_ignore_ascii_case("min-content") {
        return Some(GenericSize::MinContent);
    }
    if s.eq_ignore_ascii_case("max-content") {
        return Some(GenericSize::MaxContent);
    }
    if s.eq_ignore_ascii_case("fit-content") {
        return Some(GenericSize::FitContent);
    }
    parse_non_negative_lp(s, true, quirks_mode).map(GenericSize::LengthPercentage)
}

#[inline]
fn parse_max_size(s: &str, quirks_mode: QuirksMode) -> Option<MaxSize> {
    if s.eq_ignore_ascii_case("none") {
        return Some(GenericMaxSize::None);
    }
    if s.eq_ignore_ascii_case("min-content") {
        return Some(GenericMaxSize::MinContent);
    }
    if s.eq_ignore_ascii_case("max-content") {
        return Some(GenericMaxSize::MaxContent);
    }
    if s.eq_ignore_ascii_case("fit-content") {
        return Some(GenericMaxSize::FitContent);
    }
    parse_non_negative_lp(s, true, quirks_mode).map(GenericMaxSize::LengthPercentage)
}

#[inline]
fn parse_margin(s: &str, quirks_mode: QuirksMode) -> Option<Margin> {
    if s.eq_ignore_ascii_case("auto") {
        return Some(GenericMargin::Auto);
    }
    parse_length_percentage(s, false, true, quirks_mode).map(GenericMargin::LengthPercentage)
}

#[inline]
fn parse_font_size(s: &str, quirks_mode: QuirksMode) -> Option<FontSize> {
    if s.eq_ignore_ascii_case("smaller") {
        return Some(FontSize::Smaller);
    }
    if s.eq_ignore_ascii_case("larger") {
        return Some(FontSize::Larger);
    }
    parse_length_percentage(s, true, true, quirks_mode).map(FontSize::Length)
}

#[inline]
fn parse_font_weight(s: &str) -> Option<FontWeight> {
    if s.eq_ignore_ascii_case("normal") {
        return Some(FontWeight::Absolute(AbsoluteFontWeight::Normal));
    }
    if s.eq_ignore_ascii_case("bold") {
        return Some(FontWeight::Absolute(AbsoluteFontWeight::Bold));
    }
    if s.eq_ignore_ascii_case("bolder") {
        return Some(FontWeight::Bolder);
    }
    if s.eq_ignore_ascii_case("lighter") {
        return Some(FontWeight::Lighter);
    }
    let val = parse_css_number(s)?;
    if !(MIN_FONT_WEIGHT..=MAX_FONT_WEIGHT).contains(&val) {
        return None;
    }
    Some(FontWeight::Absolute(AbsoluteFontWeight::Weight(
        Number::new(val),
    )))
}

#[inline]
fn parse_border_side_width(s: &str, quirks_mode: QuirksMode) -> Option<BorderSideWidth> {
    if s.eq_ignore_ascii_case("medium") {
        return Some(BorderSideWidth::medium());
    }
    let (val, unit) = parse_css_number_and_unit(s)?;
    if val < 0.0 {
        return None;
    }
    if unit.eq_ignore_ascii_case("px") ||
        (unit.is_empty() && (val == 0.0 || quirks_mode == QuirksMode::Quirks))
    {
        return Some(BorderSideWidth::from_px(val));
    }
    None
}

#[inline]
fn parse_gap(
    s: &str,
) -> Option<GenericLengthPercentageOrNormal<NonNegative<LengthPercentage>>> {
    if s.eq_ignore_ascii_case("normal") {
        return Some(GenericLengthPercentageOrNormal::Normal);
    }
    parse_non_negative_lp(s, false, QuirksMode::NoQuirks)
        .map(GenericLengthPercentageOrNormal::LengthPercentage)
}

#[inline]
fn parse_border_corner_radius(s: &str) -> Option<BorderCornerRadius> {
    let lp = parse_non_negative_lp(s, false, QuirksMode::NoQuirks)?;
    Some(BorderCornerRadius::new(lp.clone(), lp))
}

// ============================================================================
// Numbers / Opacity / Z-Index
// ============================================================================

#[inline]
fn parse_opacity(s: &str) -> Option<Opacity> {
    let (val, unit) = parse_css_number_and_unit(s)?;
    if unit.is_empty() {
        Some(Opacity::from_computed_value(&val))
    } else if unit == "%" {
        let frac = val / 100.0;
        Some(Opacity::from_computed_value(&frac))
    } else {
        None
    }
}

#[inline]
fn parse_z_index(s: &str) -> Option<GenericZIndex<Integer>> {
    if s.eq_ignore_ascii_case("auto") {
        return Some(GenericZIndex::Auto);
    }
    parse_css_integer(s).map(|i| GenericZIndex::Integer(Integer::new(i)))
}

#[inline]
fn parse_non_negative_number(s: &str) -> Option<NonNegativeNumber> {
    let val = parse_css_number(s)?;
    if val < 0.0 {
        return None;
    }
    Some(NonNegativeNumber::new(val))
}

// ============================================================================
// Colors & SVG Paint
// ============================================================================

#[inline]
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[inline]
fn named_color(color: AbsoluteColor, authored_lowercase: &'static str) -> Color {
    // Match Stylo's `Color::parse_internal` which preserves lowercase authored keyword text
    // so CSSOM serialization returns `"red"`, `"transparent"`, etc.
    Color::Absolute(Box::new(SpecifiedAbsoluteColor {
        color,
        authored: Some(Box::from(authored_lowercase)),
    }))
}

fn parse_color(s: &str) -> Option<Color> {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return None;
    }

    // Hex colors: `#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`.
    if bytes[0] == b'#' {
        let hex = &bytes[1..];
        let color = match hex.len() {
            3 => {
                let r = hex_nibble(hex[0])? * 17;
                let g = hex_nibble(hex[1])? * 17;
                let b = hex_nibble(hex[2])? * 17;
                AbsoluteColor::srgb_legacy(r, g, b, 1.0)
            },
            6 => {
                let r = (hex_nibble(hex[0])? << 4) | hex_nibble(hex[1])?;
                let g = (hex_nibble(hex[2])? << 4) | hex_nibble(hex[3])?;
                let b = (hex_nibble(hex[4])? << 4) | hex_nibble(hex[5])?;
                AbsoluteColor::srgb_legacy(r, g, b, 1.0)
            },
            4 => {
                let r = hex_nibble(hex[0])? * 17;
                let g = hex_nibble(hex[1])? * 17;
                let b = hex_nibble(hex[2])? * 17;
                let a = (hex_nibble(hex[3])? * 17) as f32 / 255.0;
                AbsoluteColor::srgb_legacy(r, g, b, a)
            },
            8 => {
                let r = (hex_nibble(hex[0])? << 4) | hex_nibble(hex[1])?;
                let g = (hex_nibble(hex[2])? << 4) | hex_nibble(hex[3])?;
                let b = (hex_nibble(hex[4])? << 4) | hex_nibble(hex[5])?;
                let a = ((hex_nibble(hex[6])? << 4) | hex_nibble(hex[7])?) as f32 / 255.0;
                AbsoluteColor::srgb_legacy(r, g, b, a)
            },
            _ => return None,
        };
        return Some(Color::from_absolute_color(color));
    }

    // Legacy `rgb(r, g, b[, a])` / `rgba(r, g, b[, a])` with integer RGB channels.
    if bytes.last() == Some(&b')') {
        let open = s.find('(')?;
        let func = &s[..open];
        if !func.eq_ignore_ascii_case("rgb") && !func.eq_ignore_ascii_case("rgba") {
            return None;
        }
        let inner = &s[open + 1..bytes.len() - 1];
        if inner.contains('(') || inner.contains(')') {
            return None;
        }
        let mut parts = inner.split(',');
        let r = parse_css_integer(trim_css_whitespace(parts.next()?))?.clamp(0, 255) as u8;
        let g = parse_css_integer(trim_css_whitespace(parts.next()?))?.clamp(0, 255) as u8;
        let b = parse_css_integer(trim_css_whitespace(parts.next()?))?.clamp(0, 255) as u8;
        let alpha = match parts.next() {
            None => 1.0,
            Some(a_raw) => {
                if parts.next().is_some() {
                    return None;
                }
                let a_str = trim_css_whitespace(a_raw);
                let (val, unit) = parse_css_number_and_unit(a_str)?;
                if unit.is_empty() {
                    val.clamp(0.0, 1.0)
                } else if unit == "%" {
                    (val / 100.0).clamp(0.0, 1.0)
                } else {
                    return None;
                }
            },
        };
        return Some(Color::from_absolute_color(AbsoluteColor::srgb_legacy(
            r, g, b, alpha,
        )));
    }

    // Common named colors & CSS color keywords.
    if s.eq_ignore_ascii_case("transparent") {
        Some(named_color(AbsoluteColor::TRANSPARENT_BLACK, "transparent"))
    } else if s.eq_ignore_ascii_case("currentcolor") {
        Some(Color::CurrentColor)
    } else if s.eq_ignore_ascii_case("black") {
        Some(named_color(AbsoluteColor::BLACK, "black"))
    } else if s.eq_ignore_ascii_case("white") {
        Some(named_color(AbsoluteColor::WHITE, "white"))
    } else if s.eq_ignore_ascii_case("red") {
        Some(named_color(AbsoluteColor::srgb_legacy(255, 0, 0, 1.0), "red"))
    } else if s.eq_ignore_ascii_case("green") {
        Some(named_color(
            AbsoluteColor::srgb_legacy(0, 128, 0, 1.0),
            "green",
        ))
    } else if s.eq_ignore_ascii_case("blue") {
        Some(named_color(
            AbsoluteColor::srgb_legacy(0, 0, 255, 1.0),
            "blue",
        ))
    } else if s.eq_ignore_ascii_case("gray") {
        Some(named_color(
            AbsoluteColor::srgb_legacy(128, 128, 128, 1.0),
            "gray",
        ))
    } else if s.eq_ignore_ascii_case("grey") {
        Some(named_color(
            AbsoluteColor::srgb_legacy(128, 128, 128, 1.0),
            "grey",
        ))
    } else {
        None
    }
}

#[inline]
fn parse_svg_paint(s: &str) -> Option<SVGPaint> {
    let kind = if s.eq_ignore_ascii_case("none") {
        GenericSVGPaintKind::None
    } else {
        GenericSVGPaintKind::Color(parse_color(s)?)
    };
    Some(GenericSVGPaint {
        kind,
        fallback: GenericSVGPaintFallback::Unset,
    })
}

// ============================================================================
// Transform (`none`, `translate*`, `scale*`, `rotate`)
// ============================================================================

#[inline]
fn parse_transform_angle(s: &str) -> Option<Angle> {
    let (val, unit) = parse_css_number_and_unit(s)?;
    if unit.is_empty() {
        // CSS Transforms allows unitless zero angles (AllowUnitlessZeroAngle::Yes).
        if val == 0.0 {
            return Some(Angle::zero());
        }
        return None;
    }
    let angle_unit = if unit.eq_ignore_ascii_case("deg") {
        AngleUnit::Deg
    } else if unit.eq_ignore_ascii_case("rad") {
        AngleUnit::Rad
    } else if unit.eq_ignore_ascii_case("turn") {
        AngleUnit::Turn
    } else if unit.eq_ignore_ascii_case("grad") {
        AngleUnit::Grad
    } else {
        return None;
    };
    Some(Angle::new(NoCalcAngle::new(angle_unit, val)))
}

#[inline]
fn parse_transform_scale_arg(s: &str) -> Option<Number> {
    let (val, unit) = parse_css_number_and_unit(s)?;
    if unit.is_empty() {
        Some(Number::new(val))
    } else if unit == "%" {
        Some(Number::new(val / 100.0))
    } else {
        None
    }
}

fn parse_transform(s: &str) -> Option<Transform> {
    if s.eq_ignore_ascii_case("none") {
        return Some(Transform::none());
    }

    let mut ops: Vec<TransformOperation> = Vec::with_capacity(2);
    let mut rest = s;
    while !rest.is_empty() {
        let open = rest.find('(')?;
        let func = &rest[..open];
        if func.is_empty() || func.as_bytes().iter().any(|&b| is_css_whitespace(b) || b == b')') {
            return None;
        }
        let after_open = &rest[open + 1..];
        let close = after_open.find(')')?;
        let args = &after_open[..close];
        if args.contains('(') {
            return None;
        }

        let op = if func.eq_ignore_ascii_case("translate") {
            let mut parts = args.split(',');
            let x = parse_length_percentage(
                trim_css_whitespace(parts.next()?),
                false,
                false,
                QuirksMode::NoQuirks,
            )?;
            let y = match parts.next() {
                None => LengthPercentage::Length(NoCalcLength::from_px(0.0)),
                Some(y_raw) => {
                    if parts.next().is_some() {
                        return None;
                    }
                    parse_length_percentage(
                        trim_css_whitespace(y_raw),
                        false,
                        false,
                        QuirksMode::NoQuirks,
                    )?
                },
            };
            GenericTransformOperation::Translate(x, y)
        } else if func.eq_ignore_ascii_case("translatex") {
            if args.contains(',') {
                return None;
            }
            let x = parse_length_percentage(
                trim_css_whitespace(args),
                false,
                false,
                QuirksMode::NoQuirks,
            )?;
            GenericTransformOperation::TranslateX(x)
        } else if func.eq_ignore_ascii_case("translatey") {
            if args.contains(',') {
                return None;
            }
            let y = parse_length_percentage(
                trim_css_whitespace(args),
                false,
                false,
                QuirksMode::NoQuirks,
            )?;
            GenericTransformOperation::TranslateY(y)
        } else if func.eq_ignore_ascii_case("translate3d") {
            let mut parts = args.split(',');
            let x = parse_length_percentage(
                trim_css_whitespace(parts.next()?),
                false,
                false,
                QuirksMode::NoQuirks,
            )?;
            let y = parse_length_percentage(
                trim_css_whitespace(parts.next()?),
                false,
                false,
                QuirksMode::NoQuirks,
            )?;
            let z = parse_length_only(trim_css_whitespace(parts.next()?), false)?;
            if parts.next().is_some() {
                return None;
            }
            GenericTransformOperation::Translate3D(x, y, z)
        } else if func.eq_ignore_ascii_case("scale") {
            let mut parts = args.split(',');
            let sx = parse_transform_scale_arg(trim_css_whitespace(parts.next()?))?;
            let sy = match parts.next() {
                None => sx.clone(),
                Some(sy_raw) => {
                    if parts.next().is_some() {
                        return None;
                    }
                    parse_transform_scale_arg(trim_css_whitespace(sy_raw))?
                },
            };
            GenericTransformOperation::Scale(sx, sy)
        } else if func.eq_ignore_ascii_case("scalex") {
            if args.contains(',') {
                return None;
            }
            let sx = parse_transform_scale_arg(trim_css_whitespace(args))?;
            GenericTransformOperation::ScaleX(sx)
        } else if func.eq_ignore_ascii_case("scaley") {
            if args.contains(',') {
                return None;
            }
            let sy = parse_transform_scale_arg(trim_css_whitespace(args))?;
            GenericTransformOperation::ScaleY(sy)
        } else if func.eq_ignore_ascii_case("rotate") {
            if args.contains(',') {
                return None;
            }
            let angle = parse_transform_angle(trim_css_whitespace(args))?;
            GenericTransformOperation::Rotate(angle)
        } else {
            return None;
        };

        ops.push(op);
        rest = trim_css_whitespace(&after_open[close + 1..]);
    }

    if ops.is_empty() {
        return None;
    }
    Some(GenericTransform(OwnedSlice::from(ops)))
}

// ============================================================================
// Zero-allocation static declaration serialization for `get_property_value`
// ============================================================================

/// Sanderling: fast zero-allocation serialization for common keyword declarations in
/// `CSSStyleDeclaration::get_property_value`. Returns `None` to fall back to `ToCss`.
#[inline]
pub(crate) fn try_serialize_static_declaration(decl: &PropertyDeclaration) -> Option<&'static str> {
    if let Some(wk) = decl.get_css_wide_keyword() {
        return Some(wk.to_str());
    }
    match *decl {
        PropertyDeclaration::Display(d) => match d {
            Display::None => Some("none"),
            Display::Block => Some("block"),
            Display::Inline => Some("inline"),
            Display::InlineBlock => Some("inline-block"),
            Display::Flex => Some("flex"),
            Display::InlineFlex => Some("inline-flex"),
            Display::Grid => Some("grid"),
            Display::InlineGrid => Some("inline-grid"),
            Display::Table => Some("table"),
            Display::InlineTable => Some("inline-table"),
            Display::TableRow => Some("table-row"),
            Display::TableCell => Some("table-cell"),
            Display::Contents => Some("contents"),
            Display::FlowRoot => Some("flow-root"),
            _ => None,
        },
        PropertyDeclaration::Position(p) => Some(match p {
            PositionProperty::Static => "static",
            PositionProperty::Relative => "relative",
            PositionProperty::Absolute => "absolute",
            PositionProperty::Fixed => "fixed",
            PositionProperty::Sticky => "sticky",
        }),
        PropertyDeclaration::Visibility(v) => Some(match v {
            Visibility::Visible => "visible",
            Visibility::Hidden => "hidden",
            Visibility::Collapse => "collapse",
        }),
        PropertyDeclaration::OverflowX(o) | PropertyDeclaration::OverflowY(o) => Some(match o {
            Overflow::Visible => "visible",
            Overflow::Hidden => "hidden",
            Overflow::Scroll => "scroll",
            Overflow::Auto => "auto",
            Overflow::Clip => "clip",
        }),
        PropertyDeclaration::Float(f) => Some(match f {
            Float::Left => "left",
            Float::Right => "right",
            Float::None => "none",
            Float::InlineStart => "inline-start",
            Float::InlineEnd => "inline-end",
        }),
        PropertyDeclaration::PointerEvents(pe) => match pe {
            PointerEvents::Auto => Some("auto"),
            PointerEvents::None => Some("none"),
            _ => None,
        },
        PropertyDeclaration::BoxSizing(bs) => Some(match bs {
            BoxSizing::ContentBox => "content-box",
            BoxSizing::BorderBox => "border-box",
        }),
        PropertyDeclaration::FlexDirection(fd) => Some(match fd {
            FlexDirection::Row => "row",
            FlexDirection::RowReverse => "row-reverse",
            FlexDirection::Column => "column",
            FlexDirection::ColumnReverse => "column-reverse",
        }),
        PropertyDeclaration::UserSelect(us) => Some(match us {
            UserSelect::Auto => "auto",
            UserSelect::Text => "text",
            UserSelect::None => "none",
            UserSelect::Contain => "contain",
            UserSelect::All => "all",
        }),
        PropertyDeclaration::TextAlign(TextAlign::Keyword(kw)) => match kw {
            TextAlignKeyword::Start => Some("start"),
            TextAlignKeyword::Left => Some("left"),
            TextAlignKeyword::Right => Some("right"),
            TextAlignKeyword::Center => Some("center"),
            TextAlignKeyword::Justify => Some("justify"),
            TextAlignKeyword::End => Some("end"),
            _ => None,
        },
        PropertyDeclaration::Cursor(ref c) if c.images.is_empty() => match c.keyword {
            CursorKind::Auto => Some("auto"),
            CursorKind::Default => Some("default"),
            CursorKind::Pointer => Some("pointer"),
            CursorKind::Text => Some("text"),
            CursorKind::Move => Some("move"),
            CursorKind::NotAllowed => Some("not-allowed"),
            CursorKind::None => Some("none"),
            _ => None,
        },
        PropertyDeclaration::Width(GenericSize::Auto) |
        PropertyDeclaration::Height(GenericSize::Auto) |
        PropertyDeclaration::MinWidth(GenericSize::Auto) |
        PropertyDeclaration::MinHeight(GenericSize::Auto) |
        PropertyDeclaration::Left(GenericInset::Auto) |
        PropertyDeclaration::Top(GenericInset::Auto) |
        PropertyDeclaration::Right(GenericInset::Auto) |
        PropertyDeclaration::Bottom(GenericInset::Auto) |
        PropertyDeclaration::MarginTop(GenericMargin::Auto) |
        PropertyDeclaration::MarginRight(GenericMargin::Auto) |
        PropertyDeclaration::MarginBottom(GenericMargin::Auto) |
        PropertyDeclaration::MarginLeft(GenericMargin::Auto) |
        PropertyDeclaration::ZIndex(GenericZIndex::Auto) => Some("auto"),
        PropertyDeclaration::MaxWidth(GenericMaxSize::None) |
        PropertyDeclaration::MaxHeight(GenericMaxSize::None) => Some("none"),
        PropertyDeclaration::RowGap(GenericLengthPercentageOrNormal::Normal) |
        PropertyDeclaration::ColumnGap(GenericLengthPercentageOrNormal::Normal) => Some("normal"),
        PropertyDeclaration::Transform(ref t) if t.0.is_empty() => Some("none"),
        _ => None,
    }
}
