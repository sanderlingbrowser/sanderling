/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: lengths in the attributes of formulas.

use app_units::Au;
use fonts::FontMetrics;
use style::properties::ComputedValues;
use style::values::computed::font::LineHeight;

use crate::context::LayoutContext;

/// A `<length-percentage>` in an attribute.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct MathLength {
    value: f32,
    unit: Unit,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Unit {
    Pixels,
    Percent,
    Em,
    Ex,
    Ch,
    Cap,
    Ic,
    Lh,
    Rem,
    Rlh,
    ViewportWidth,
    ViewportHeight,
    ViewportMin,
    ViewportMax,
}

impl MathLength {
    pub(super) fn parse(text: &str) -> Option<Self> {
        let (number, unit) = text.split_at(length_of_number(text));
        let value = number
            .parse::<f32>()
            .ok()
            .filter(|value| value.is_finite())?;
        let units = [
            ("px", 1., Unit::Pixels),
            ("%", 1., Unit::Percent),
            ("em", 1., Unit::Em),
            ("ex", 1., Unit::Ex),
            ("ch", 1., Unit::Ch),
            ("cap", 1., Unit::Cap),
            ("ic", 1., Unit::Ic),
            ("lh", 1., Unit::Lh),
            ("rem", 1., Unit::Rem),
            ("rlh", 1., Unit::Rlh),
            ("in", 96., Unit::Pixels),
            ("cm", 96. / 2.54, Unit::Pixels),
            ("mm", 96. / 25.4, Unit::Pixels),
            ("q", 96. / 101.6, Unit::Pixels),
            ("pt", 96. / 72., Unit::Pixels),
            ("pc", 16., Unit::Pixels),
            ("vw", 1., Unit::ViewportWidth),
            ("vi", 1., Unit::ViewportWidth),
            ("vh", 1., Unit::ViewportHeight),
            ("vb", 1., Unit::ViewportHeight),
            ("vmin", 1., Unit::ViewportMin),
            ("vmax", 1., Unit::ViewportMax),
        ];
        if unit.is_empty() {
            return (value == 0.).then_some(Self {
                value,
                unit: Unit::Pixels,
            });
        }
        units
            .into_iter()
            .find(|(name, ..)| unit.eq_ignore_ascii_case(name))
            .map(|(_, factor, unit)| Self {
                value: value * factor,
                unit,
            })
    }

    pub(super) fn is_percentage(&self) -> bool {
        self.unit == Unit::Percent
    }

    pub(super) fn resolve(
        &self,
        layout_context: &LayoutContext,
        style: &ComputedValues,
        metrics: &FontMetrics,
        percentage_basis: Au,
    ) -> Au {
        let em = style.get_font().font_size.computed_size().px();
        let or_half_em = |length: Option<Au>| length.map_or(em / 2., |length| length.to_f32_px());
        let device = layout_context.style_context.stylist.device();
        let viewport = || {
            let size = device.au_viewport_size();
            (
                size.width.to_f32_px() / 100.,
                size.height.to_f32_px() / 100.,
            )
        };
        let unit = match self.unit {
            Unit::Pixels => 1.,
            Unit::Percent => percentage_basis.to_f32_px() / 100.,
            Unit::Em => em,
            Unit::Ex => or_half_em(Some(metrics.x_height).filter(|height| *height > Au(0))),
            Unit::Ch => or_half_em(metrics.zero_horizontal_advance),
            Unit::Cap => metrics.ascent.to_f32_px(),
            Unit::Ic => metrics
                .ic_horizontal_advance
                .map_or(em, |length| length.to_f32_px()),
            Unit::Lh => match style.get_font().line_height {
                LineHeight::Normal => metrics.line_gap.to_f32_px(),
                LineHeight::Number(number) => em * number.0,
                LineHeight::Length(length) => length.0.px(),
            },
            Unit::Rlh => device.root_line_height().px(),
            Unit::Rem => device.root_font_size().px(),
            Unit::ViewportWidth => viewport().0,
            Unit::ViewportHeight => viewport().1,
            Unit::ViewportMin => viewport().0.min(viewport().1),
            Unit::ViewportMax => viewport().0.max(viewport().1),
        };
        Au::from_f32_px(self.value * unit)
    }
}

/// How many bytes of a text are a number as in CSS. The "e" of "1em" is not part of it.
fn length_of_number(text: &str) -> usize {
    let bytes = text.as_bytes();
    let digits = |from: usize| {
        bytes[from.min(bytes.len())..]
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count()
    };
    let is_sign = |index: usize| matches!(bytes.get(index), Some(b'+' | b'-'));
    let mut end = usize::from(is_sign(0));
    end += digits(end);
    if bytes.get(end) == Some(&b'.') && digits(end + 1) > 0 {
        end += 1 + digits(end + 1);
    }
    if matches!(bytes.get(end), Some(b'e' | b'E')) {
        let exponent = end + 1 + usize::from(is_sign(end + 1));
        if digits(exponent) > 0 {
            end = exponent + digits(exponent);
        }
    }
    end
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengths() {
        let parse = |text| MathLength::parse(text).map(|length| (length.value, length.unit));
        assert_eq!(parse("1em"), Some((1., Unit::Em)));
        assert_eq!(parse("-.5EX"), Some((-0.5, Unit::Ex)));
        assert_eq!(parse("1e2px"), Some((100., Unit::Pixels)));
        assert_eq!(parse("50%"), Some((50., Unit::Percent)));
        assert_eq!(parse("0"), Some((0., Unit::Pixels)));
        for invalid in ["", "1", "em", "1 em", "1.px", "é", "thin", "-"] {
            assert_eq!(parse(invalid), None);
        }
    }
}
