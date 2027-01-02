/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: the layout of formulas.
//! <https://w3c.github.io/mathml-core/#presentation-markup>

use app_units::{Au, MIN_AU};
use fonts::{FontMetrics, FontRef, MathConstant, StretchAxis, StretchedGlyph};
use icu_locale_core::LanguageIdentifier;
use icu_locale_core::subtags::Language;
use style::Zero;
use style::logical_geometry::LogicalAxis;
use style::properties::ComputedValues;
use style::properties::longhands::math_shift::computed_value::T as MathShift;
use style::properties::longhands::math_style::computed_value::T as MathStyle;
use style::values::specified::align::AlignFlags;
use style::values::specified::box_::DisplayOutside;
use style::values::specified::text::TextAlignKeyword;

use super::dictionary::{OperatorFlags, OperatorForm};
use super::lengths::MathLength;
use super::{DrawnGlyphs, MathContainer, MathDrawing, MathKind, Operator, SpaceAttributes};
use crate::containing_block::{
    ConstraintSpace, ContainingBlock, ContainingBlockSize, IndefiniteContainingBlock,
    IndefiniteContainingBlockSize,
};
use crate::context::LayoutContext;
use crate::flow::inline::text_run::get_font_for_first_font_for_style;
use crate::formatting_contexts::{Baselines, IndependentFormattingContext};
use crate::fragment_tree::{
    BoxFragment, CollapsedBlockMargins, Fragment, FragmentAndLogicalRect, FragmentChildren,
    FragmentFlags,
    PhysicalBoxSides, SpecificLayoutInfo,
};
use crate::geom::{LogicalRect, LogicalSides, LogicalVec2};
use crate::layout_box_base::IndependentFormattingContextLayoutResult;
use crate::positioned::{AbsolutelyPositionedBox, PositioningContext, StaticPositionRect};
use crate::sizing::{
    ComputeInlineContentSizes, InlineContentSizesResult, LazySize, Size, SizeConstraint,
};
use crate::style_ext::{Clamp, ContentBoxSizesAndPBM, PaddingBorderMargin};
use crate::taffy::TaffyItemBoxInner;

/// How deep an operator can be in the elements that it stretches with.
const MAX_OPERATOR_DEPTH: usize = 64;

/// How long an operator should be.
#[derive(Clone, Copy)]
struct Stretch {
    target: StretchTarget,
    form: OperatorForm,
}

#[derive(Clone, Copy)]
enum StretchTarget {
    Block { ascent: Au, descent: Au },
    Inline(Au),
}

/// The size of a part of a formula.
#[derive(Clone, Copy, Debug, Default)]
struct MathSize {
    inline: Au,
    /// From the baseline to the top.
    ascent: Au,
    /// From the baseline to the bottom.
    descent: Au,
}

impl MathSize {
    fn include(&mut self, ascent: Au, descent: Au) {
        self.ascent = self.ascent.max(ascent);
        self.descent = self.descent.max(descent);
    }

    fn block(&self) -> Au {
        self.ascent + self.descent
    }
}

/// A child that was laid out, but has no place yet. Its size includes the margins.
struct ChildLayout {
    index: usize,
    size: MathSize,
    content_size: LogicalVec2<Au>,
    pbm: PaddingBorderMargin,
    margin: LogicalSides<Au>,
    positioning_context: PositioningContext,
    result: IndependentFormattingContextLayoutResult,
}

impl ChildLayout {
    fn italics_correction(&self) -> Au {
        match &self.result.specific_layout_info {
            Some(SpecificLayoutInfo::Math(drawing)) => drawing.italics_correction,
            _ => Au::zero(),
        }
    }
}

/// A glyph that was made longer, with its place.
struct PlacedGlyph {
    font: FontRef,
    rect: LogicalRect<Au>,
    pieces: Vec<(u32, f32, f32)>,
}

/// The glyph of an operator or a root, and its size.
struct GlyphLayout {
    font: FontRef,
    size: MathSize,
    pieces: Vec<(u32, f32, f32)>,
    italics_correction: Au,
}

/// What a parent has to know about the operator in a child.
#[derive(Clone, Copy)]
struct OperatorProperties {
    flags: OperatorFlags,
    lspace: Au,
    rspace: Au,
}

impl OperatorProperties {
    fn stretches_in_block_axis(&self) -> bool {
        self.flags.contains(OperatorFlags::STRETCHY)
            && !self.flags.contains(OperatorFlags::HORIZONTAL)
    }

    fn stretches_in_inline_axis(&self) -> bool {
        self.flags
            .contains(OperatorFlags::STRETCHY | OperatorFlags::HORIZONTAL)
    }

}

fn is_display_style(style: &ComputedValues) -> bool {
    style.get_font().math_style == MathStyle::Normal
}

/// The sub- and the superscript of one column. Either can be missing.
type ScriptPair = (Option<ChildLayout>, Option<ChildLayout>);

/// Puts the parts of one element together. Blocks positions are relative to the baseline and go
/// down from there.
struct MathFormattingContext<'a> {
    container: &'a MathContainer,
    layout_context: &'a LayoutContext<'a>,
    font: Option<FontRef>,
    stretch: Option<Stretch>,
    children: Vec<(ChildLayout, LogicalVec2<Au>)>,
    bars: Vec<LogicalRect<Au>>,
    glyphs: Vec<PlacedGlyph>,
    italics_correction: Au,
    /// Whether everything is in the middle if the box has another width.
    is_centered: bool,
}

impl MathContainer {
    pub(crate) fn layout(
        &self,
        layout_context: &LayoutContext,
        positioning_context: &mut PositioningContext,
        containing_block_for_children: &ContainingBlock,
        lazy_block_size: &LazySize,
    ) -> IndependentFormattingContextLayoutResult {
        let mut context = MathFormattingContext::new(self, layout_context, None);
        let size = context.layout();
        context.finish(
            size,
            positioning_context,
            containing_block_for_children,
            lazy_block_size,
        )
    }

    fn with_child<T>(
        &self,
        index: usize,
        callback: impl FnOnce(&IndependentFormattingContext) -> T,
    ) -> Option<T> {
        match &self.children.get(index)?.borrow().taffy_level_box {
            TaffyItemBoxInner::InFlowBox(context) => Some(callback(context)),
            TaffyItemBoxInner::OutOfFlowAbsolutelyPositionedBox(..) => None,
        }
    }

    /// The children that count for the layout.
    fn in_flow_children(&self) -> Vec<usize> {
        (0..self.children.len())
            .filter(|index| self.with_child(*index, |_| ()).is_some())
            .collect()
    }

    /// <https://w3c.github.io/mathml-core/#dfn-space-like>
    fn is_space_like(&self, depth: usize) -> bool {
        match &self.kind {
            MathKind::Text | MathKind::Space(..) => true,
            MathKind::Row { is_root: false } | MathKind::Padded(..)
                if depth < MAX_OPERATOR_DEPTH =>
            {
                (0..self.children.len()).all(|index| self.is_space_like_child(index, depth + 1))
            }
            _ => false,
        }
    }

    fn is_space_like_child(&self, index: usize, depth: usize) -> bool {
        self.with_child(index, |child| {
            child
                .math_container()
                .is_some_and(|child| child.is_space_like(depth))
        })
        .unwrap_or(true)
    }

    /// Calls a function with the operator that decides how this element stretches and how much
    /// space is around it, if there is one.
    /// <https://w3c.github.io/mathml-core/#embellished-operators>
    fn core_operator<T>(
        &self,
        depth: usize,
        callback: &dyn Fn(&MathContainer, &Operator) -> T,
    ) -> Option<T> {
        if depth > MAX_OPERATOR_DEPTH {
            return None;
        }
        match &self.kind {
            MathKind::Operator(operator) => Some(callback(self, operator)),
            MathKind::Row { is_root: false } | MathKind::Padded(..) => {
                let mut found = None;
                for index in 0..self.children.len() {
                    if self.is_space_like_child(index, depth + 1) {
                        continue;
                    }
                    if found.is_some() {
                        return None;
                    }
                    found = Some(self.core_operator_of_child(index, depth + 1, callback)?);
                }
                found
            }
            MathKind::Fraction { .. }
            | MathKind::Subscript
            | MathKind::Superscript
            | MathKind::SubscriptAndSuperscript
            | MathKind::Multiscripts
            | MathKind::Under { .. }
            | MathKind::Over { .. }
            | MathKind::UnderAndOver { .. } => {
                let first = (0..self.children.len())
                    .find(|index| self.with_child(*index, |_| ()).is_some())?;
                self.core_operator_of_child(first, depth + 1, callback)
            }
            MathKind::Row { is_root: true }
            | MathKind::Cell
            | MathKind::Text
            | MathKind::Space(..)
            | MathKind::SquareRoot
            | MathKind::Root
            | MathKind::Prescripts => None,
        }
    }

    fn core_operator_of_child<T>(
        &self,
        index: usize,
        depth: usize,
        callback: &dyn Fn(&MathContainer, &Operator) -> T,
    ) -> Option<T> {
        self.with_child(index, |child| {
            child.math_container()?.core_operator(depth, callback)
        })?
    }
}

impl ComputeInlineContentSizes for MathContainer {
    fn compute_inline_content_sizes(
        &self,
        layout_context: &LayoutContext,
        _: &ConstraintSpace,
    ) -> InlineContentSizesResult {
        let size = MathFormattingContext::new(self, layout_context, None).layout();
        InlineContentSizesResult {
            sizes: size.inline.into(),
            depends_on_block_constraints: false,
        }
    }
}

impl<'a> MathFormattingContext<'a> {
    fn new(
        container: &'a MathContainer,
        layout_context: &'a LayoutContext<'a>,
        stretch: Option<Stretch>,
    ) -> Self {
        Self {
            container,
            layout_context,
            font: get_font_for_first_font_for_style(&container.style, &layout_context.font_context),
            stretch,
            children: Vec::new(),
            bars: Vec::new(),
            glyphs: Vec::new(),
            italics_correction: Au::zero(),
            is_centered: false,
        }
    }

    fn style(&self) -> &'a ComputedValues {
        &self.container.style
    }

    /// A constant of the font in pixels, or what it is if the font has no `MATH` table.
    fn constant(&self, constant: MathConstant, fallback: impl FnOnce(&FontMetrics) -> f32) -> Au {
        let Some(font) = &self.font else {
            return Au::zero();
        };
        let value = font
            .math_table()
            .and_then(|table| table.constant(constant))
            .unwrap_or_else(|| fallback(font.metrics()));
        Au::from_f32_px(value)
    }

    fn percentage(&self, constant: MathConstant, fallback: f32) -> f32 {
        self.font
            .as_ref()
            .and_then(|font| font.math_table()?.percentage(constant))
            .unwrap_or(fallback)
    }

    fn axis_height(&self) -> Au {
        self.constant(MathConstant::AxisHeight, |metrics| {
            metrics.x_height.to_f32_px() / 2.
        })
    }

    fn language(&self) -> Language {
        LanguageIdentifier::try_from_locale_bytes(self.style().get_font()._x_lang.0.as_bytes())
            .map_or(Language::UNKNOWN, |identifier| identifier.language)
    }

    fn resolve_length(&self, length: &MathLength, percentage_basis: Au) -> Au {
        resolve_length(
            length,
            self.layout_context,
            self.style(),
            self.font.as_ref(),
            percentage_basis,
        )
    }

    fn layout(&mut self) -> MathSize {
        let children = self.container.in_flow_children();
        let container = self.container;
        match (&container.kind, &*children) {
            (MathKind::Operator(operator), _) => self.layout_operator(operator, &children),
            (MathKind::Space(attributes), _) => self.size_of_space(attributes),
            (MathKind::Padded(attributes), _) => self.layout_padded(attributes, &children),
            (MathKind::Fraction { line_thickness }, [numerator, denominator]) => {
                self.layout_fraction(line_thickness.as_ref(), *numerator, *denominator)
            }
            (MathKind::SquareRoot, _) => self.layout_root(&children, None),
            (MathKind::Root, [base, degree]) => self.layout_root(&[*base], Some(*degree)),
            (MathKind::Subscript, [base, subscript]) => {
                self.layout_scripts(*base, &[(Some(*subscript), None)], &[])
            }
            (MathKind::Superscript, [base, superscript]) => {
                self.layout_scripts(*base, &[(None, Some(*superscript))], &[])
            }
            (MathKind::SubscriptAndSuperscript, [base, subscript, superscript]) => {
                self.layout_scripts(*base, &[(Some(*subscript), Some(*superscript))], &[])
            }
            (MathKind::Multiscripts, [base, scripts @ ..]) => {
                self.layout_multiscripts(*base, scripts, &children)
            }
            (MathKind::Under { is_accent }, [base, under]) => {
                self.layout_under_and_over(*base, Some((*under, *is_accent)), None)
            }
            (MathKind::Over { is_accent }, [base, over]) => {
                self.layout_under_and_over(*base, None, Some((*over, *is_accent)))
            }
            (
                MathKind::UnderAndOver {
                    is_accent_under,
                    is_accent,
                },
                [base, under, over],
            ) => self.layout_under_and_over(
                *base,
                Some((*under, *is_accent_under)),
                Some((*over, *is_accent)),
            ),
            _ => self.layout_row(&children),
        }
    }

    /// Lays out a child at its preferred size, or stretched.
    fn layout_child(&self, index: usize, stretch: Option<Stretch>) -> Option<ChildLayout> {
        self.container.with_child(index, |child| {
            self.layout_independent_child(index, child, stretch)
        })
    }

    fn layout_independent_child(
        &self,
        index: usize,
        child: &IndependentFormattingContext,
        stretch: Option<Stretch>,
    ) -> ChildLayout {
        let layout_context = self.layout_context;
        let style = child.style();
        let layout_style = child.layout_style();
        let is_table = layout_style.is_table();
        let ContentBoxSizesAndPBM {
            content_box_sizes,
            pbm,
            ..
        } = layout_style.content_box_sizes_and_padding_border_margin(&IndefiniteContainingBlock {
            size: IndefiniteContainingBlockSize::new(None, None),
            style: &self.container.style,
        });
        let margin = pbm.margin.map(|margin| margin.auto_is(Au::zero));
        let preferred_aspect_ratio = child.preferred_aspect_ratio(&pbm.padding_border_sums);

        let block_size = content_box_sizes
            .block
            .resolve_extrinsic(Size::FitContent, Au::zero(), None);

        // A stretched child is not in any cache. Its own children are.
        let stretched = stretch.and_then(|stretch| {
            let mut context =
                MathFormattingContext::new(child.math_container()?, layout_context, Some(stretch));
            let size = context.layout();
            Some((context, size))
        });

        let content_sizes = || match &stretched {
            Some((_, size)) => size.inline.into(),
            None => {
                let constraint_space =
                    ConstraintSpace::new(block_size, style, preferred_aspect_ratio);
                child
                    .inline_content_sizes(layout_context, &constraint_space)
                    .sizes
                    .max_content
                    .into()
            }
        };
        let (inline_size, min_size, max_size) = content_box_sizes.inline.resolve_each(
            Size::FitContent,
            Au::zero,
            None,
            content_sizes,
            is_table,
        );
        let inline_size = inline_size.clamp_between_extremums(min_size, max_size);
        let lazy_block_size = LazySize::new(
            &content_box_sizes.block,
            LogicalAxis::Block,
            Size::FitContent,
            Au::zero,
            None,
            is_table,
            None,
        );
        let containing_block_for_children = ContainingBlock {
            size: ContainingBlockSize::new(inline_size, block_size),
            style,
        };

        let mut positioning_context = PositioningContext::default();
        let result = match stretched {
            Some((context, size)) => context.finish(
                size,
                &mut positioning_context,
                &containing_block_for_children,
                &lazy_block_size,
            ),
            None => child.layout(
                layout_context,
                &mut positioning_context,
                &containing_block_for_children,
                &ContainingBlock {
                    size: ContainingBlockSize::new(Au::zero(), SizeConstraint::default()),
                    style: &self.container.style,
                },
                preferred_aspect_ratio,
                &lazy_block_size,
            ),
        };
        let content_size = LogicalVec2 {
            inline: result.content_inline_size_for_table.unwrap_or(inline_size),
            block: lazy_block_size.resolve(|| result.content_block_size),
        };

        let above = margin.block_start + pbm.padding.block_start + pbm.border.block_start;
        let below = margin.block_end + pbm.padding.block_end + pbm.border.block_end;
        let block_size = above + content_size.block + below;
        let ascent = if is_table {
            // The middle of a table is at the height of a minus.
            block_size / 2 + self.axis_height()
        } else {
            result
                .baselines
                .first
                .map_or(block_size, |baseline| above + baseline)
        };
        ChildLayout {
            index,
            size: MathSize {
                inline: content_size.inline + pbm.padding_border_sums.inline + margin.inline_sum(),
                ascent,
                descent: block_size - ascent,
            },
            content_size,
            pbm,
            margin,
            positioning_context,
            result,
        }
    }

    /// Puts a child where its margin box begins at `inline` and its baseline is at `block`.
    fn place(&mut self, child: ChildLayout, inline: Au, block: Au) {
        self.children.push((child, LogicalVec2 { inline, block }));
    }

    fn place_glyph(&mut self, glyph: GlyphLayout, inline: Au, block: Au) {
        self.glyphs.push(PlacedGlyph {
            font: glyph.font,
            rect: LogicalRect {
                start_corner: LogicalVec2 {
                    inline,
                    block: block - glyph.size.ascent,
                },
                size: LogicalVec2 {
                    inline: glyph.size.inline,
                    block: glyph.size.block(),
                },
            },
            pieces: glyph.pieces,
        });
    }

    fn place_bar(&mut self, inline: Au, block: Au, length: Au, thickness: Au) {
        if thickness > Au::zero() && length > Au::zero() {
            self.bars.push(LogicalRect {
                start_corner: LogicalVec2 { inline, block },
                size: LogicalVec2 {
                    inline: length,
                    block: thickness,
                },
            });
        }
    }

    /// How a child stretches and what space is around it, if it is an operator.
    fn operator_properties(&self, index: usize, form: OperatorForm) -> Option<OperatorProperties> {
        let layout_context = self.layout_context;
        self.container
            .core_operator_of_child(index, 0, &|container, operator| {
                let defaults = operator.defaults(form);
                let em = container.style.get_font().font_size.computed_size().px();
                let space = |length: &Option<MathLength>, default: u8| {
                    let default = Au::from_f32_px(em * f32::from(default) / 18.);
                    let Some(length) = length else {
                        return default;
                    };
                    let font = get_font_for_first_font_for_style(
                        &container.style,
                        &layout_context.font_context,
                    );
                    resolve_length(
                        length,
                        layout_context,
                        &container.style,
                        font.as_ref(),
                        default,
                    )
                };
                OperatorProperties {
                    flags: defaults.flags,
                    lspace: space(&operator.lspace, defaults.lspace),
                    rspace: space(&operator.rspace, defaults.rspace),
                }
            })
    }

    /// The form of an operator that an element around this one decides about.
    fn outer_form(&self) -> OperatorForm {
        self.stretch
            .map_or(OperatorForm::Infix, |stretch| stretch.form)
    }

    /// <https://w3c.github.io/mathml-core/#layout-of-mrow>
    fn layout_row(&mut self, children: &[usize]) -> MathSize {
        let mut visible = children
            .iter()
            .filter(|index| !self.container.is_space_like_child(**index, 0));
        let first = visible.next();
        let last = visible.next_back();
        let operators: Vec<_> = children
            .iter()
            .map(|index| {
                // <https://w3c.github.io/mathml-core/#dfn-algorithm-for-determining-the-form-of-an-embellished-operator>
                let form = match last.is_some() {
                    _ if self.stretch.is_some() => self.outer_form(),
                    true if first == Some(index) => OperatorForm::Prefix,
                    true if last == Some(index) => OperatorForm::Postfix,
                    _ => OperatorForm::Infix,
                };
                self.operator_properties(*index, form)
                    .map(|operator| (operator, form))
            })
            .collect();

        // The space around the operator of a row is outside of that row.
        // In `<mroot>` there is none.
        let has_spaces = !matches!(self.container.kind, MathKind::Root);
        let is_operator = matches!(
            self.container.kind,
            MathKind::Row { .. } | MathKind::Padded(..)
        ) && self.container.core_operator(0, &|_, _| ()).is_some();

        let stretches = |operator: &Option<(OperatorProperties, OperatorForm)>| match operator {
            Some((operator, _)) if is_operator => {
                self.stretch.is_some() && operator.flags.contains(OperatorFlags::STRETCHY)
            }
            Some((operator, _)) => operator.stretches_in_block_axis(),
            None => false,
        };
        let mut layouts: Vec<Option<ChildLayout>> = children
            .iter()
            .zip(&operators)
            .map(|(index, operator)| match stretches(operator) {
                true => None,
                false => self.layout_child(*index, None),
            })
            .collect();

        if layouts.iter().any(Option::is_none) {
            let mut size = MathSize::default();
            if layouts.iter().all(Option::is_none) {
                for index in children {
                    if let Some(child) = self.layout_child(*index, None) {
                        size.include(child.size.ascent, child.size.descent);
                    }
                }
            } else {
                let mut sizes = layouts.iter().flatten().map(|child| child.size);
                if let Some(first) = sizes.next() {
                    size = sizes.fold(first, |mut size, child| {
                        size.include(child.ascent, child.descent);
                        size
                    });
                }
            }
            let target = match self.stretch {
                Some(stretch) => stretch.target,
                None => StretchTarget::Block {
                    ascent: size.ascent,
                    descent: size.descent,
                },
            };
            for ((index, operator), layout) in children.iter().zip(&operators).zip(&mut layouts) {
                if layout.is_none() {
                    let form = operator.map_or(OperatorForm::Infix, |(_, form)| form);
                    *layout = self.layout_child(*index, Some(Stretch { target, form }));
                }
            }
        }

        let mut inline = Au::zero();
        let mut size: Option<MathSize> = None;
        for (layout, operator) in layouts.into_iter().zip(operators) {
            let Some(layout) = layout else {
                continue;
            };
            let operator = operator.filter(|_| has_spaces && !is_operator);
            if let Some((operator, _)) = operator {
                inline += operator.lspace;
            }
            size.get_or_insert(layout.size)
                .include(layout.size.ascent, layout.size.descent);
            let advance = layout.size.inline;
            self.place(layout, inline, Au::zero());
            inline += advance;
            if let Some((operator, _)) = operator {
                inline += operator.rspace;
            }
        }
        MathSize {
            inline: inline.max(Au::zero()),
            ..size.unwrap_or_default()
        }
    }

    /// <https://w3c.github.io/mathml-core/#space-mspace>
    fn size_of_space(&self, attributes: &SpaceAttributes) -> MathSize {
        let resolve = |length: &Option<MathLength>| {
            length
                .as_ref()
                .filter(|length| !length.is_percentage())
                .map_or(Au::zero(), |length| self.resolve_length(length, Au::zero()))
        };
        let ascent = resolve(&attributes.height);
        MathSize {
            inline: resolve(&attributes.width).max(Au::zero()),
            ascent,
            descent: resolve(&attributes.depth).max(-ascent),
        }
    }

    /// <https://w3c.github.io/mathml-core/#adjust-space-around-content-mpadded>
    fn layout_padded(&mut self, attributes: &SpaceAttributes, children: &[usize]) -> MathSize {
        let content = self.layout_row(children);
        let resolve = |length: &Option<MathLength>, default: Au| {
            length
                .as_ref()
                .filter(|length| !length.is_percentage())
                .map_or(default, |length| self.resolve_length(length, Au::zero()))
        };
        let inline_offset = resolve(&attributes.lspace, Au::zero()).max(Au::zero());
        let block_offset = -resolve(&attributes.voffset, Au::zero());
        let ascent = resolve(&attributes.height, content.ascent);
        let size = MathSize {
            inline: resolve(&attributes.width, content.inline).max(Au::zero()),
            ascent,
            descent: resolve(&attributes.depth, content.descent).max(-ascent),
        };
        for (_, position) in &mut self.children {
            position.inline += inline_offset;
            position.block += block_offset;
        }
        size
    }

    /// <https://w3c.github.io/mathml-core/#fractions-mfrac>
    fn layout_fraction(
        &mut self,
        line_thickness: Option<&MathLength>,
        numerator: usize,
        denominator: usize,
    ) -> MathSize {
        self.is_centered = true;
        let numerator_stretch = self.stretch;
        let (Some(numerator), Some(denominator)) = (
            self.layout_child(numerator, numerator_stretch),
            self.layout_child(denominator, None),
        ) else {
            return MathSize::default();
        };
        let default_thickness = self.constant(MathConstant::FractionRuleThickness, rule_thickness);
        let thickness = line_thickness
            .map_or(default_thickness, |length| {
                self.resolve_length(length, default_thickness)
            })
            .max(Au::zero());
        let axis = self.axis_height();
        let is_display = is_display_style(self.style());

        let (mut numerator_shift, mut denominator_shift);
        let mut size = MathSize {
            inline: numerator.size.inline.max(denominator.size.inline),
            ..Default::default()
        };
        if thickness > Au::zero() {
            let gap = |constant| {
                self.constant(constant, |metrics| {
                    rule_thickness(metrics) * pick(is_display, 3., 1.)
                })
            };
            let numerator_gap = gap(pick(
                is_display,
                MathConstant::FractionNumDisplayStyleGapMin,
                MathConstant::FractionNumeratorGapMin,
            ));
            let denominator_gap = gap(pick(
                is_display,
                MathConstant::FractionDenomDisplayStyleGapMin,
                MathConstant::FractionDenominatorGapMin,
            ));
            let shift = |constant| self.constant(constant, |_| 0.);
            numerator_shift = shift(pick(
                is_display,
                MathConstant::FractionNumeratorDisplayStyleShiftUp,
                MathConstant::FractionNumeratorShiftUp,
            ));
            denominator_shift = shift(pick(
                is_display,
                MathConstant::FractionDenominatorDisplayStyleShiftDown,
                MathConstant::FractionDenominatorShiftDown,
            ));
            numerator_shift =
                numerator_shift.max(axis + thickness / 2 + numerator_gap + numerator.size.descent);
            denominator_shift = denominator_shift
                .max(thickness / 2 - axis + denominator_gap + denominator.size.ascent);
            size.include(axis + thickness / 2, thickness / 2 - axis);
            self.place_bar(Au::zero(), -axis - thickness / 2, size.inline, thickness);
        } else {
            let shift = |constant| self.constant(constant, |_| 0.);
            numerator_shift = shift(pick(
                is_display,
                MathConstant::StackTopDisplayStyleShiftUp,
                MathConstant::StackTopShiftUp,
            ));
            denominator_shift = shift(pick(
                is_display,
                MathConstant::StackBottomDisplayStyleShiftDown,
                MathConstant::StackBottomShiftDown,
            ));
            let min_gap = self.constant(
                pick(
                    is_display,
                    MathConstant::StackDisplayStyleGapMin,
                    MathConstant::StackGapMin,
                ),
                |metrics| rule_thickness(metrics) * pick(is_display, 7., 3.),
            );
            let gap = (numerator_shift - numerator.size.descent)
                + (denominator_shift - denominator.size.ascent);
            if gap < min_gap {
                let missing = min_gap - gap;
                numerator_shift += missing / 2;
                denominator_shift += missing - missing / 2;
            }
        }

        let sizes = (numerator.size, denominator.size);
        size.include(
            numerator_shift + sizes.0.ascent,
            sizes.0.descent - numerator_shift,
        );
        size.include(
            sizes.1.ascent - denominator_shift,
            denominator_shift + sizes.1.descent,
        );
        self.place(
            numerator,
            (size.inline - sizes.0.inline) / 2,
            -numerator_shift,
        );
        self.place(
            denominator,
            (size.inline - sizes.1.inline) / 2,
            denominator_shift,
        );
        size
    }

    /// <https://w3c.github.io/mathml-core/#radicals-msqrt-mroot>
    fn layout_root(&mut self, base: &[usize], degree: Option<usize>) -> MathSize {
        let base = self.layout_row(base);
        let thickness = self.constant(MathConstant::RadicalRuleThickness, rule_thickness);
        let extra_ascender = self.constant(MathConstant::RadicalExtraAscender, rule_thickness);
        let gap = match is_display_style(self.style()) {
            true => self.constant(MathConstant::RadicalDisplayStyleVerticalGap, |metrics| {
                rule_thickness(metrics) + metrics.x_height.to_f32_px() / 4.
            }),
            false => self.constant(MathConstant::RadicalVerticalGap, |metrics| {
                rule_thickness(metrics) * 1.25
            }),
        };

        let sign = self.layout_root_sign(base.block() + gap + thickness);
        let sign_size = sign.as_ref().map(|sign| sign.size).unwrap_or_default();
        let bar_top = base.ascent + gap + thickness;
        let mut size = MathSize {
            inline: Au::zero(),
            ascent: bar_top + extra_ascender,
            descent: base.descent.max(sign_size.block() - bar_top),
        };

        let mut inline = Au::zero();
        if let Some(degree) = degree.and_then(|degree| self.layout_child(degree, None)) {
            let em = self.font.as_ref().map(|font| font.metrics().em_size);
            let em = em.unwrap_or_default().to_f32_px();
            let kern_before =
                self.constant(MathConstant::RadicalKernBeforeDegree, |_| em * 5. / 18.);
            let kern_after =
                self.constant(MathConstant::RadicalKernAfterDegree, |_| em * -10. / 18.);
            let raise = self.percentage(MathConstant::RadicalDegreeBottomRaisePercent, 0.6);
            let bottom = size.descent - (sign_size.block() + extra_ascender).scale_by(raise);
            let baseline = bottom - degree.size.descent;
            size.include(degree.size.ascent - baseline, bottom);

            let start = kern_before.max(Au::zero());
            inline = start + degree.size.inline;
            let advance = kern_after.max(-inline);
            self.place(degree, start, baseline);
            inline += advance;
        }

        for (child, position) in &mut self.children {
            if degree != Some(child.index) {
                position.inline += inline + sign_size.inline;
            }
        }
        if let Some(sign) = sign {
            let baseline = sign.size.ascent - bar_top;
            self.place_glyph(sign, inline, baseline);
        }
        inline += sign_size.inline;
        self.place_bar(inline, -bar_top, base.inline, thickness);
        size.inline = inline + base.inline;
        size
    }

    /// The sign of a root, at least as high as `height`.
    fn layout_root_sign(&self, height: Au) -> Option<GlyphLayout> {
        let character = '\u{221A}';
        let font = self.font_for_character(character)?;
        let glyph = self.glyph_of_character(&font, character)?;
        let target = height.to_f32_px();
        let stretched = font
            .math_table()
            .and_then(|table| table.stretch(glyph, StretchAxis::Vertical, target));
        if let Some(stretched) = stretched {
            return Some(vertical_glyph(font, stretched));
        }

        // Without a font for formulas, take a larger letter.
        let bounds = font.typographic_bounds(glyph);
        let size = font.metrics().em_size;
        let (font, glyph) = if bounds.size.height > 0. && bounds.size.height < target {
            let size = size
                .scale_by(target / bounds.size.height)
                .min(Au::from_px(2000));
            let larger = self
                .layout_context
                .font_context
                .font_group_with_size(self.style().clone_font(), size)
                .find_by_codepoint(
                    &self.layout_context.font_context,
                    character,
                    None,
                    self.language(),
                )
                .and_then(|font| {
                    let glyph = self.glyph_of_character(&font, character)?;
                    Some((font, glyph))
                });
            larger.unwrap_or((font, glyph))
        } else {
            (font, glyph)
        };
        let length = font.typographic_bounds(glyph).size.height;
        Some(vertical_glyph(
            font,
            StretchedGlyph {
                pieces: vec![(glyph, 0.)],
                length,
                italics_correction: 0.,
            },
        ))
    }

    /// Mirrored if the text goes from right to left.
    fn glyph_of_character(&self, font: &FontRef, character: char) -> Option<u32> {
        match self.style().writing_mode.is_bidi_ltr() {
            true => font.glyph_index(character),
            false => font.glyph_from_right_to_left(character),
        }
    }

    fn font_for_character(&self, character: char) -> Option<FontRef> {
        if let Some(font) = &self.font
            && font.glyph_index(character).is_some()
        {
            return Some(font.clone());
        }
        let font_context = &self.layout_context.font_context;
        font_context
            .font_group(self.style().clone_font())
            .find_by_codepoint(font_context, character, None, self.language())
    }

    /// <https://w3c.github.io/mathml-core/#operator-fence-separator-or-accent-mo>
    fn layout_operator(&mut self, operator: &Operator, children: &[usize]) -> MathSize {
        let text = children
            .first()
            .and_then(|index| self.layout_child(*index, None));
        let text_size = text.as_ref().map(|text| text.size).unwrap_or_default();
        if let Some(glyph) = self.stretched_operator(operator, text_size) {
            let size = glyph.size;
            self.italics_correction = glyph.italics_correction;
            self.place_glyph(glyph, Au::zero(), Au::zero());
            return size;
        }
        if let Some(text) = text {
            self.place(text, Au::zero(), Au::zero());
        }
        text_size
    }

    /// The glyph of an operator that is larger than usual.
    fn stretched_operator(&self, operator: &Operator, text: MathSize) -> Option<GlyphLayout> {
        let defaults = operator.defaults(self.outer_form());
        let is_large =
            defaults.flags.contains(OperatorFlags::LARGE) && is_display_style(self.style());
        let can_stretch =
            self.stretch.is_some() && defaults.flags.contains(OperatorFlags::STRETCHY);
        if !is_large && !can_stretch {
            return None;
        }
        let character = operator.character()?;
        let font = self.font_for_character(character)?;
        let table = font.math_table()?;
        let glyph = self.glyph_of_character(&font, character)?;
        let is_horizontal = defaults.flags.contains(OperatorFlags::HORIZONTAL);
        let is_symmetric = defaults.flags.contains(OperatorFlags::SYMMETRIC);
        let axis = self.axis_height();

        match self
            .stretch
            .filter(|_| can_stretch)
            .map(|stretch| stretch.target)
        {
            Some(StretchTarget::Inline(target)) if is_horizontal => {
                let stretched =
                    table.stretch(glyph, StretchAxis::Horizontal, target.to_f32_px())?;
                return Some(horizontal_glyph(font.clone(), stretched));
            }
            Some(StretchTarget::Block { ascent, descent }) if !is_horizontal => {
                let (mut ascent, mut descent) = (ascent, descent);
                if is_symmetric {
                    // As much above the height of a minus as below it.
                    let half = (ascent - axis).max(descent + axis);
                    ascent = half + axis;
                    descent = half - axis;
                }
                // <https://w3c.github.io/mathml-core/#dfn-minsize>
                let own_size =
                    Au::from_f32_px(font.typographic_bounds(glyph).size.height).min(text.block());
                let resolve =
                    |length: &MathLength| self.resolve_length(length, own_size).max(Au::zero());
                let min_size = operator.min_size.as_ref().map_or(own_size, resolve);
                let max_size = operator
                    .max_size
                    .as_ref()
                    .map(resolve)
                    .map(|size| size.max(min_size));
                let target = (ascent + descent).max(Au::zero());
                let wanted = target.clamp_between_extremums(min_size, max_size);
                if wanted != target {
                    // It grows and shrinks from the height of a minus.
                    let above = match target.is_zero() || is_symmetric {
                        true => wanted / 2,
                        false => (ascent - axis)
                            .max(Au::zero())
                            .scale_by(wanted.to_f32_px() / target.to_f32_px()),
                    };
                    ascent = above + axis;
                }
                let stretched = table.stretch(glyph, StretchAxis::Vertical, wanted.to_f32_px())?;
                let mut layout = vertical_glyph(font.clone(), stretched);
                let block = layout.size.block();
                layout.size.ascent = ascent + (block - wanted) / 2;
                layout.size.descent = block - layout.size.ascent;
                return Some(layout);
            }
            _ => {}
        }

        if !is_large {
            return None;
        }
        let min_height = table.constant(MathConstant::DisplayOperatorMinHeight)?;
        let stretched = table.stretch(glyph, StretchAxis::Vertical, min_height)?;
        let mut layout = vertical_glyph(font.clone(), stretched);
        if is_symmetric {
            let block = layout.size.block();
            layout.size.ascent = block / 2 + axis;
            layout.size.descent = block - layout.size.ascent;
        }
        Some(layout)
    }

    /// <https://w3c.github.io/mathml-core/#prescripts-and-tensor-indices-mmultiscripts>
    fn layout_multiscripts(
        &mut self,
        base: usize,
        scripts: &[usize],
        children: &[usize],
    ) -> MathSize {
        let is_separator = |index: &usize| {
            self.container
                .with_child(*index, |child| {
                    child
                        .math_container()
                        .is_some_and(|child| matches!(child.kind, MathKind::Prescripts))
                })
                .unwrap_or_default()
        };
        let mut parts = scripts.split(is_separator);
        let after = parts.next().unwrap_or_default();
        let before = parts.next().unwrap_or_default();
        if is_separator(&base)
            || parts.next().is_some()
            || after.len() % 2 != 0
            || before.len() % 2 != 0
        {
            return self.layout_row(children);
        }
        let pairs = |scripts: &[usize]| {
            scripts
                .chunks_exact(2)
                .map(|pair| (Some(pair[0]), Some(pair[1])))
                .collect::<Vec<_>>()
        };
        let size = self.layout_scripts(base, &pairs(after), &pairs(before));
        // The separator lies in the middle of the base.
        if let Some(separator) = scripts.iter().copied().find(|index| is_separator(index)) &&
            let Some(separator) = self.layout_child(separator, None) &&
            let Some((base, position)) = self.children.iter().find(|(child, _)| child.index == base)
        {
            let middle = |child: &ChildLayout| {
                (child.size.descent - child.margin.block_end - child.size.ascent +
                    child.margin.block_start) /
                    2
            };
            let block = position.block + middle(base) - middle(&separator);
            let inline = position.inline;
            self.place(separator, inline, block);
        }
        size
    }

    /// Each pair is a sub- and a superscript.
    /// <https://w3c.github.io/mathml-core/#subscripts-and-superscripts-msub-msup-msubsup>
    fn layout_scripts(
        &mut self,
        base: usize,
        after: &[(Option<usize>, Option<usize>)],
        before: &[(Option<usize>, Option<usize>)],
    ) -> MathSize {
        let Some(base) = self.layout_child(base, self.stretch) else {
            return MathSize::default();
        };
        let layout = |scripts: &[(Option<usize>, Option<usize>)]| -> Vec<ScriptPair> {
            let layout = |index: &Option<usize>| self.layout_child((*index)?, None);
            scripts
                .iter()
                .map(|(subscript, superscript)| (layout(subscript), layout(superscript)))
                .collect()
        };
        let after = layout(after);
        let before = layout(before);

        let x_height = |metrics: &FontMetrics| metrics.x_height.to_f32_px();
        let subscript_shift_down = self.constant(MathConstant::SubscriptShiftDown, |metrics| {
            metrics.em_size.to_f32_px() / 5.
        });
        let subscript_drop = self.constant(MathConstant::SubscriptBaselineDropMin, |_| 0.);
        let subscript_top_max = self.constant(MathConstant::SubscriptTopMax, |metrics| {
            x_height(metrics) * 0.8
        });
        let superscript_shift_up = self.constant(
            match self.style().get_font().math_shift {
                MathShift::Compact => MathConstant::SuperscriptShiftUpCramped,
                _ => MathConstant::SuperscriptShiftUp,
            },
            |metrics| metrics.em_size.to_f32_px() / 3.,
        );
        let superscript_drop = self.constant(MathConstant::SuperscriptBaselineDropMax, |_| 0.);
        let superscript_bottom_min = self.constant(MathConstant::SuperscriptBottomMin, |metrics| {
            x_height(metrics) / 4.
        });
        let superscript_bottom_max = self
            .constant(MathConstant::SuperscriptBottomMaxWithSubscript, |metrics| {
                x_height(metrics) * 0.8
            });
        let min_gap = self.constant(MathConstant::SubSuperscriptGapMin, |metrics| {
            rule_thickness(metrics) * 4.
        });
        let space_after = self.constant(MathConstant::SpaceAfterScript, |metrics| {
            metrics.em_size.to_f32_px() / 24.
        });

        // All scripts of an element are at the same heights.
        let mut subscript_shift = Au::zero();
        let mut superscript_shift = Au::zero();
        for (subscript, superscript) in after.iter().chain(&before) {
            let mut down = Au::zero();
            let mut up = Au::zero();
            if let Some(subscript) = subscript {
                down = subscript_shift_down
                    .max(base.size.descent + subscript_drop)
                    .max(subscript.size.ascent - subscript_top_max);
            }
            if let Some(superscript) = superscript {
                up = superscript_shift_up
                    .max(base.size.ascent - superscript_drop)
                    .max(superscript_bottom_min + superscript.size.descent);
            }
            if let (Some(subscript), Some(superscript)) = (subscript, superscript) {
                let mut gap = (down - subscript.size.ascent) + (up - superscript.size.descent);
                if gap < min_gap {
                    let bottom = up - superscript.size.descent;
                    let raise = (superscript_bottom_max - bottom)
                        .min(min_gap - gap)
                        .max(Au::zero());
                    up += raise;
                    gap += raise;
                    down += (min_gap - gap).max(Au::zero());
                }
            }
            subscript_shift = subscript_shift.max(down);
            superscript_shift = superscript_shift.max(up);
        }

        let mut size = base.size;
        for (subscript, superscript) in after.iter().chain(&before) {
            if let Some(subscript) = subscript {
                size.include(
                    subscript.size.ascent - subscript_shift,
                    subscript.size.descent + subscript_shift,
                );
            }
            if let Some(superscript) = superscript {
                size.include(
                    superscript.size.ascent + superscript_shift,
                    superscript.size.descent - superscript_shift,
                );
            }
        }

        let length = |script: &Option<ChildLayout>| {
            script
                .as_ref()
                .map_or(Au::zero(), |script| script.size.inline)
        };
        let mut inline = Au::zero();
        for (subscript, superscript) in before {
            let width = length(&subscript).max(length(&superscript));
            inline += space_after + width;
            if let Some(subscript) = subscript {
                let start = inline - subscript.size.inline;
                self.place(subscript, start, subscript_shift);
            }
            if let Some(superscript) = superscript {
                let start = inline - superscript.size.inline;
                self.place(superscript, start, -superscript_shift);
            }
        }
        let italics_correction = base.italics_correction();
        let base_length = base.size.inline;
        self.place(base, inline, Au::zero());
        inline += base_length;
        for (column, (subscript, superscript)) in after.into_iter().enumerate() {
            // The first subscript goes below a large operator that leans to the right.
            let correction = match column {
                0 => italics_correction,
                _ => Au::zero(),
            };
            let width = (length(&subscript) - correction).max(length(&superscript));
            if let Some(subscript) = subscript {
                self.place(subscript, inline - correction, subscript_shift);
            }
            if let Some(superscript) = superscript {
                self.place(superscript, inline, -superscript_shift);
            }
            inline += width.max(Au::zero()) + space_after;
        }
        size.inline = inline;
        size
    }

    /// The booleans say whether something is an accent.
    /// <https://w3c.github.io/mathml-core/#underscripts-and-overscripts-munder-mover-munderover>
    fn layout_under_and_over(
        &mut self,
        base: usize,
        under: Option<(usize, bool)>,
        over: Option<(usize, bool)>,
    ) -> MathSize {
        let base_operator = self.operator_properties(base, self.outer_form());
        if !is_display_style(self.style())
            && base_operator
                .is_some_and(|operator| operator.flags.contains(OperatorFlags::MOVABLE_LIMITS))
        {
            let scripts = (under.map(|(index, _)| index), over.map(|(index, _)| index));
            return self.layout_scripts(base, &[scripts], &[]);
        }

        // Arrows and braces become as long as the longest other part.
        let parts = [
            Some(base),
            under.map(|under| under.0),
            over.map(|over| over.0),
        ];
        let stretches: [bool; 3] = std::array::from_fn(|part| {
            parts[part]
                .and_then(|index| {
                    self.operator_properties(
                        index,
                        match part {
                            0 => self.outer_form(),
                            _ => OperatorForm::Postfix,
                        },
                    )
                })
                .is_some_and(|operator| operator.stretches_in_inline_axis())
        });
        let mut layouts: [Option<ChildLayout>; 3] = std::array::from_fn(|part| {
            let stretch = match (part, self.stretch) {
                (0, Some(stretch)) if matches!(stretch.target, StretchTarget::Block { .. }) => {
                    Some(stretch)
                }
                _ => None,
            };
            self.layout_child(parts[part]?, stretch)
        });
        if stretches.contains(&true) {
            let longest = |only_others: bool| {
                layouts
                    .iter()
                    .zip(stretches)
                    .filter(|(_, stretches)| !only_others || !*stretches)
                    .filter_map(|(layout, _)| Some(layout.as_ref()?.size.inline))
                    .max()
            };
            let mut target = longest(true).or_else(|| longest(false)).unwrap_or_default();
            if let Some(Stretch {
                target: StretchTarget::Inline(outer),
                ..
            }) = self.stretch
            {
                target = target.max(outer);
            }
            for part in 0..3 {
                if let Some(index) = parts[part].filter(|_| stretches[part]) {
                    layouts[part] = self.layout_child(
                        index,
                        Some(Stretch {
                            target: StretchTarget::Inline(target),
                            form: match part {
                                0 => self.outer_form(),
                                _ => OperatorForm::Postfix,
                            },
                        }),
                    );
                }
            }
        }
        self.is_centered = true;
        let [Some(base), under_layout, over_layout] = layouts else {
            return MathSize::default();
        };

        let is_large = base_operator
            .is_some_and(|operator| operator.flags.contains(OperatorFlags::LARGE));
        let is_stretched = stretches[0];
        let zero = |_: &FontMetrics| 0.;
        let mut size = base.size;
        let mut under_shift = Au::zero();
        let mut over_shift = Au::zero();
        if let (Some(layout), Some((_, is_accent))) = (&under_layout, under) {
            let (gap, shift, extra) = if is_large {
                (
                    self.constant(MathConstant::LowerLimitGapMin, zero),
                    self.constant(MathConstant::LowerLimitBaselineDropMin, zero),
                    Au::zero(),
                )
            } else if is_stretched {
                (
                    self.constant(MathConstant::StretchStackGapBelowMin, zero),
                    self.constant(MathConstant::StretchStackBottomShiftDown, zero),
                    Au::zero(),
                )
            } else {
                let gap = self.constant(MathConstant::UnderbarVerticalGap, |metrics| {
                    rule_thickness(metrics) * 3.
                });
                (
                    if is_accent { Au::zero() } else { gap },
                    MIN_AU,
                    self.constant(MathConstant::UnderbarExtraDescender, rule_thickness),
                )
            };
            under_shift = base.size.descent + shift.max(gap + layout.size.ascent);
            size.include(
                layout.size.ascent - under_shift,
                under_shift + layout.size.descent + extra,
            );
        }
        if let (Some(layout), Some((_, is_accent))) = (&over_layout, over) {
            let (gap, shift, extra) = if is_large {
                (
                    self.constant(MathConstant::UpperLimitGapMin, zero),
                    self.constant(MathConstant::UpperLimitBaselineRiseMin, zero),
                    Au::zero(),
                )
            } else if is_stretched {
                (
                    self.constant(MathConstant::StretchStackGapAboveMin, zero),
                    self.constant(MathConstant::StretchStackTopShiftUp, zero),
                    Au::zero(),
                )
            } else {
                let gap = if is_accent {
                    // An accent over a low letter is as high as over others.
                    let height = self.constant(MathConstant::AccentBaseHeight, |metrics| {
                        metrics.x_height.to_f32_px()
                    });
                    (height - base.size.ascent).max(Au::zero())
                } else {
                    self.constant(MathConstant::OverbarVerticalGap, |metrics| {
                        rule_thickness(metrics) * 3.
                    })
                };
                (
                    gap,
                    MIN_AU,
                    self.constant(MathConstant::OverbarExtraAscender, rule_thickness),
                )
            };
            over_shift = base.size.ascent + shift.max(gap + layout.size.descent);
            size.include(
                over_shift + layout.size.ascent + extra,
                layout.size.descent - over_shift,
            );
        }

        // What is above a large operator that leans to the right is further to the right.
        let correction = base.italics_correction() / 2;
        let base_length = base.size.inline;
        let starts = |layout: &Option<ChildLayout>, correction: Au| {
            layout
                .as_ref()
                .map(|layout| (base_length - layout.size.inline) / 2 + correction)
        };
        let under_start = starts(&under_layout, -correction);
        let over_start = starts(&over_layout, correction);
        let first = Au::zero()
            .min(under_start.unwrap_or_default())
            .min(over_start.unwrap_or_default());
        let end = |layout: &Option<ChildLayout>, start: Option<Au>| {
            layout
                .as_ref()
                .zip(start)
                .map_or(Au::zero(), |(layout, start)| start + layout.size.inline)
        };
        size.inline = base_length
            .max(end(&under_layout, under_start))
            .max(end(&over_layout, over_start))
            - first;
        self.place(base, -first, Au::zero());
        if let Some((under, start)) = under_layout.zip(under_start) {
            self.place(under, start - first, under_shift);
        }
        if let Some((over, start)) = over_layout.zip(over_start) {
            self.place(over, start - first, -over_shift);
        }
        size
    }

    /// Creates the fragments, once the size of the content box is known.
    fn finish(
        self,
        size: MathSize,
        positioning_context: &mut PositioningContext,
        containing_block: &ContainingBlock,
        lazy_block_size: &LazySize,
    ) -> IndependentFormattingContextLayoutResult {
        let writing_mode = self.style().writing_mode;
        let content_block_size = size.block().max(Au::zero());
        let content_size = LogicalVec2 {
            inline: containing_block.inline_size(),
            block: lazy_block_size.resolve(|| content_block_size),
        };
        let free_space = (content_size.inline - size.inline).max(Au::zero());
        let is_ltr = writing_mode.is_bidi_ltr();
        let offset = LogicalVec2 {
            inline: match &self.container.kind {
                _ if self.is_centered => (content_size.inline - size.inline) / 2,
                MathKind::Row { is_root: true }
                    if self.style().get_box().display.outside() == DisplayOutside::Block =>
                {
                    free_space / 2
                }
                MathKind::Cell => match self.style().get_text_align() {
                    TextAlignKeyword::Center | TextAlignKeyword::MozCenter => free_space / 2,
                    TextAlignKeyword::End => free_space,
                    TextAlignKeyword::Right | TextAlignKeyword::MozRight if is_ltr => free_space,
                    TextAlignKeyword::Left | TextAlignKeyword::MozLeft if !is_ltr => free_space,
                    _ => Au::zero(),
                },
                _ => Au::zero(),
            },
            block: size.ascent,
        };

        let mut bars = self.bars;
        if matches!(self.container.kind, MathKind::Fraction { .. }) {
            // The line of a fraction is as long as its box.
            for bar in &mut bars {
                bar.start_corner.inline = -offset.inline;
                bar.size.inline = content_size.inline;
            }
        }
        let to_physical = |rect: &LogicalRect<Au>| {
            LogicalRect {
                start_corner: rect.start_corner + offset,
                size: rect.size,
            }
            .as_physical(writing_mode, content_size)
        };
        let mut drawing = MathDrawing {
            bars: bars.iter().map(to_physical).collect(),
            glyphs: Vec::new(),
            italics_correction: self.italics_correction,
        };
        for glyph in self.glyphs {
            drawing.glyphs.push(DrawnGlyphs {
                font: glyph.font.key(
                    self.layout_context.painter_id,
                    &self.layout_context.font_context,
                ),
                rect: to_physical(&glyph.rect),
                pieces: glyph.pieces,
            });
        }

        let mut fragments = Vec::with_capacity(self.container.children.len());
        // In the order of the document, which is also how they are painted.
        let mut children = self.children;
        children.sort_by_key(|(child, _)| child.index);
        for (child, position) in children {
            let fragment = self.container.with_child(child.index, |context| {
                finish_child(
                    child,
                    context,
                    self.layout_context,
                    position + offset,
                    positioning_context,
                    &ContainingBlock {
                        size: ContainingBlockSize::new(
                            content_size.inline,
                            SizeConstraint::default(),
                        ),
                        style: &self.container.style,
                    },
                    content_size,
                )
            });
            fragments.extend(fragment);
        }
        for child in &self.container.children {
            let child = child.borrow();
            let TaffyItemBoxInner::OutOfFlowAbsolutelyPositionedBox(positioned_box) =
                &child.taffy_level_box
            else {
                continue;
            };
            let hoisted_box = AbsolutelyPositionedBox::to_hoisted(
                positioned_box.clone(),
                StaticPositionRect::new(
                    LogicalRect {
                        start_corner: LogicalVec2::default(),
                        size: content_size,
                    },
                    writing_mode,
                ),
                LogicalVec2 {
                    inline: AlignFlags::START,
                    block: AlignFlags::START,
                },
                writing_mode,
            );
            let hoisted_fragment = hoisted_box.fragment.clone();
            positioning_context.push(hoisted_box);
            fragments.push(FragmentAndLogicalRect::new(
                Fragment::AbsoluteOrFixedPositionedPlaceholder(hoisted_fragment),
                LogicalRect::default(),
            ));
        }

        let has_drawing = !drawing.bars.is_empty() || !drawing.glyphs.is_empty();
        let baseline = Some(size.ascent);
        IndependentFormattingContextLayoutResult {
            fragments: FragmentChildren::Logical(fragments),
            content_block_size,
            collapsible_margins_in_children: CollapsedBlockMargins::zero(),
            content_inline_size_for_table: None,
            baselines: Baselines {
                first: baseline,
                last: baseline,
            },
            depends_on_block_constraints: false,
            specific_layout_info: has_drawing.then(|| SpecificLayoutInfo::Math(Box::new(drawing))),
        }
    }
}

fn finish_child(
    mut child: ChildLayout,
    context: &IndependentFormattingContext,
    layout_context: &LayoutContext,
    position: LogicalVec2<Au>,
    positioning_context: &mut PositioningContext,
    containing_block: &ContainingBlock,
    container_size: LogicalVec2<Au>,
) -> FragmentAndLogicalRect {
    let writing_mode = containing_block.style.writing_mode;
    let pbm = &child.pbm;
    let content_rect = LogicalRect {
        start_corner: LogicalVec2 {
            inline: position.inline
                + child.margin.inline_start
                + pbm.border.inline_start
                + pbm.padding.inline_start,
            block: position.block - child.size.ascent
                + child.margin.block_start
                + pbm.border.block_start
                + pbm.padding.block_start,
        },
        size: child.content_size,
    };
    let fragment = positioning_context.layout_maybe_position_relative_fragment(
        layout_context,
        containing_block,
        &context.base,
        |positioning_context| {
            child
                .positioning_context
                .adjust_static_position_of_hoisted_fragments(
                    &content_rect,
                    writing_mode,
                    Zero::zero(),
                );
            positioning_context.append(child.positioning_context);
            // Painted in one piece, also if it has `display: inline-table`.
            let mut fragment_info = context.base_fragment_info();
            fragment_info
                .flags
                .insert(FragmentFlags::IS_FLEX_OR_GRID_ITEM);
            let fragment = BoxFragment::new(
                fragment_info,
                context.style().clone(),
                child.result.fragments,
                content_rect.as_physical(writing_mode, container_size),
                PhysicalBoxSides {
                    padding: pbm.padding.to_physical(writing_mode),
                    border: pbm.border.to_physical(writing_mode),
                    margin: child.margin.to_physical(writing_mode),
                },
                child.result.specific_layout_info,
            )
            .with_baselines(child.result.baselines);
            crate::fragment_tree::WithLogicalRect::new(fragment, content_rect)
        },
    );
    let logical_rect = fragment.logical_rect;
    let fragment = Fragment::Box(fragment.fragment.into_arc());
    context.base.set_fragment(fragment.clone());
    FragmentAndLogicalRect::new(fragment, logical_rect)
}

fn resolve_length(
    length: &MathLength,
    layout_context: &LayoutContext,
    style: &ComputedValues,
    font: Option<&FontRef>,
    percentage_basis: Au,
) -> Au {
    let metrics = font.map_or_else(FontMetrics::empty, |font| font.metrics().clone());
    length.resolve(layout_context, style, &metrics, percentage_basis)
}

/// Chooses between the values for formulas in their own line and for those within text.
fn pick<T>(is_display: bool, display: T, text: T) -> T {
    if is_display { display } else { text }
}

/// How thick lines are in a font without a `MATH` table.
fn rule_thickness(metrics: &FontMetrics) -> f32 {
    metrics.underline_size.to_f32_px()
}

/// A glyph with its bottom on the baseline at first if it has several pieces, and otherwise where
/// the font has it.
fn vertical_glyph(font: FontRef, stretched: StretchedGlyph) -> GlyphLayout {
    let mut inline = 0f32;
    let (mut height, mut depth) = (stretched.length, 0.);
    if let [(glyph, _)] = &*stretched.pieces {
        let bounds = font.typographic_bounds(*glyph);
        height = bounds.size.height;
        depth = -bounds.origin.y;
    }
    let pieces = stretched
        .pieces
        .iter()
        .map(|(glyph, offset)| {
            inline = inline.max(font.glyph_h_advance(*glyph) as f32);
            let bottom = font.typographic_bounds(*glyph).origin.y;
            (*glyph, 0., height - offset + bottom)
        })
        .collect();
    GlyphLayout {
        font,
        size: MathSize {
            inline: Au::from_f32_px(inline),
            ascent: Au::from_f32_px(height - depth),
            descent: Au::from_f32_px(depth),
        },
        pieces,
        italics_correction: Au::from_f32_px(stretched.italics_correction),
    }
}

fn horizontal_glyph(font: FontRef, stretched: StretchedGlyph) -> GlyphLayout {
    let (mut ascent, mut descent) = (f32::MIN, f32::MIN);
    for (glyph, _) in &stretched.pieces {
        let bounds = font.typographic_bounds(*glyph);
        ascent = ascent.max(bounds.origin.y + bounds.size.height);
        descent = descent.max(-bounds.origin.y);
    }
    GlyphLayout {
        font,
        size: MathSize {
            inline: Au::from_f32_px(stretched.length),
            ascent: Au::from_f32_px(ascent),
            descent: Au::from_f32_px(descent),
        },
        pieces: stretched
            .pieces
            .iter()
            .map(|(glyph, offset)| (*glyph, *offset, ascent))
            .collect(),
        italics_correction: Au::zero(),
    }
}
