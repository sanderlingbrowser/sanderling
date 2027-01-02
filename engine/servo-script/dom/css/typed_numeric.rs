/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: the units of CSS and the arithmetic of their types, for `CSSNumericValue`.
//! Style has such things too, but with 32-bit numbers and fewer units.

/// <https://drafts.css-houdini.org/css-typed-om-1/#cssnumericvalue-base-type>
#[derive(Clone, Copy, Debug, MallocSizeOf, PartialEq)]
pub(crate) enum BaseType {
    Length,
    Angle,
    Time,
    Frequency,
    Resolution,
    Flex,
    Percent,
}

const BASE_TYPES: usize = 7;

const OTHER_THAN_PERCENT: [BaseType; BASE_TYPES - 1] = [
    BaseType::Length,
    BaseType::Angle,
    BaseType::Time,
    BaseType::Frequency,
    BaseType::Resolution,
    BaseType::Flex,
];

/// A unit, `number` and `percent` included.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Unit {
    pub(crate) name: &'static str,
    /// `None` for `number`.
    base: Option<BaseType>,
    /// The unit that all compatible ones can be expressed in.
    canonical: &'static str,
    /// How many of those one is.
    factor: f64,
}

impl Unit {
    /// Finds a unit by its name in any case.
    pub(crate) fn find(name: &str) -> Option<Unit> {
        use BaseType::*;
        let name = name.to_ascii_lowercase();
        macro_rules! units {
            ($($name:literal => $base:expr, $canonical:literal, $factor:expr;)*
             relative: $($relative:literal)*) => {
                match &*name {
                    $($name => Some(Unit {
                        name: $name, base: $base, canonical: $canonical, factor: $factor,
                    }),)*
                    $($relative => Some(Unit {
                        name: $relative, base: Some(Length), canonical: $relative, factor: 1.,
                    }),)*
                    _ => None,
                }
            };
        }
        units! {
            "number" => None, "number", 1.;
            "percent" => Some(Percent), "percent", 1.;
            "px" => Some(Length), "px", 1.;
            "cm" => Some(Length), "px", 96. / 2.54;
            "mm" => Some(Length), "px", 96. / 25.4;
            "q" => Some(Length), "px", 96. / 101.6;
            "in" => Some(Length), "px", 96.;
            "pt" => Some(Length), "px", 96. / 72.;
            "pc" => Some(Length), "px", 16.;
            "deg" => Some(Angle), "deg", 1.;
            "grad" => Some(Angle), "deg", 0.9;
            "rad" => Some(Angle), "deg", 180. / std::f64::consts::PI;
            "turn" => Some(Angle), "deg", 360.;
            "s" => Some(Time), "s", 1.;
            "ms" => Some(Time), "s", 0.001;
            "hz" => Some(Frequency), "hz", 1.;
            "khz" => Some(Frequency), "hz", 1000.;
            "dppx" => Some(Resolution), "dppx", 1.;
            "x" => Some(Resolution), "dppx", 1.;
            "dpi" => Some(Resolution), "dppx", 1. / 96.;
            "dpcm" => Some(Resolution), "dppx", 2.54 / 96.;
            "fr" => Some(Flex), "fr", 1.;
            relative:
            "em" "rem" "ex" "rex" "cap" "rcap" "ch" "rch" "ic" "ric" "lh" "rlh"
            "vw" "vh" "vi" "vb" "vmin" "vmax"
            "svw" "svh" "svi" "svb" "svmin" "svmax"
            "lvw" "lvh" "lvi" "lvb" "lvmin" "lvmax"
            "dvw" "dvh" "dvi" "dvb" "dvmin" "dvmax"
            "cqw" "cqh" "cqi" "cqb" "cqmin" "cqmax"
        }
    }

    pub(crate) fn numeric_type(&self) -> NumericType {
        let mut numeric_type = NumericType::default();
        if let Some(base) = self.base {
            numeric_type.powers[base as usize] = 1;
        }
        numeric_type
    }

    /// The same quantity in another unit, if the two are compatible.
    fn convert(&self, value: f64, to: &Unit) -> Option<f64> {
        if self.name == to.name {
            return Some(value);
        }
        (self.canonical == to.canonical).then(|| value * self.factor / to.factor)
    }
}

/// <https://drafts.css-houdini.org/css-typed-om-1/#cssnumericvalue-type>
#[derive(Clone, Debug, Default, MallocSizeOf, PartialEq)]
pub(crate) struct NumericType {
    powers: [i32; BASE_TYPES],
    percent_hint: Option<BaseType>,
}

impl NumericType {
    pub(crate) fn power(&self, base: BaseType) -> i32 {
        self.powers[base as usize]
    }

    pub(crate) fn percent_hint(&self) -> Option<BaseType> {
        self.percent_hint
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#apply-the-percent-hint>
    fn apply_percent_hint(&mut self, hint: BaseType) -> Option<()> {
        self.percent_hint = Some(hint);
        if hint != BaseType::Percent {
            let percent = std::mem::take(&mut self.powers[BaseType::Percent as usize]);
            let power = &mut self.powers[hint as usize];
            *power = power.checked_add(percent)?;
        }
        Some(())
    }

    /// Gives both the same hint, if that is possible.
    fn share_percent_hint(&mut self, other: &mut NumericType) -> Option<()> {
        match (self.percent_hint, other.percent_hint) {
            (Some(one), Some(two)) if one != two => None,
            (Some(hint), None) => other.apply_percent_hint(hint),
            (None, Some(hint)) => self.apply_percent_hint(hint),
            _ => Some(()),
        }
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#cssnumericvalue-add-two-types>
    pub(crate) fn add(&self, other: &NumericType) -> Option<NumericType> {
        let (mut one, mut two) = (self.clone(), other.clone());
        one.share_percent_hint(&mut two)?;
        if one.powers == two.powers {
            return Some(one);
        }
        let has_percent = [&one, &two]
            .iter()
            .any(|this| this.power(BaseType::Percent) != 0);
        if !has_percent {
            return None;
        }
        OTHER_THAN_PERCENT.into_iter().find_map(|hint| {
            let (mut one, mut two) = (one.clone(), two.clone());
            one.apply_percent_hint(hint)?;
            two.apply_percent_hint(hint)?;
            (one.powers == two.powers).then_some(one)
        })
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#cssnumericvalue-multiply-two-types>
    pub(crate) fn multiply(&self, other: &NumericType) -> Option<NumericType> {
        let (mut one, mut two) = (self.clone(), other.clone());
        one.share_percent_hint(&mut two)?;
        for (power, other) in one.powers.iter_mut().zip(two.powers) {
            *power = power.checked_add(other)?;
        }
        Some(one)
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#cssnumericvalue-invert-a-type>
    pub(crate) fn invert(&self) -> Option<NumericType> {
        let mut inverted = self.clone();
        for power in &mut inverted.powers {
            *power = power.checked_neg()?;
        }
        Some(inverted)
    }

    /// Whether this is the given type to the power of one, or a number.
    fn is_only(&self, base: Option<BaseType>) -> bool {
        let mut powers = [0; BASE_TYPES];
        if let Some(base) = base {
            powers[base as usize] = 1;
        }
        self.powers == powers
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#cssnumericvalue-match>
    pub(crate) fn matches(&self, base: BaseType) -> bool {
        self.is_only(Some(base)) && self.percent_hint.is_none()
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#cssnumericvalue-match>
    pub(crate) fn matches_length_percentage(&self) -> bool {
        (self.is_only(Some(BaseType::Length)) &&
            matches!(self.percent_hint, None | Some(BaseType::Length))) ||
            (self.is_only(Some(BaseType::Percent)) &&
                matches!(self.percent_hint, None | Some(BaseType::Percent)))
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#cssnumericvalue-match>
    pub(crate) fn matches_number(&self) -> bool {
        self.is_only(None) && self.percent_hint.is_none()
    }
}

/// How many terms a product of sums may have. A page could make them grow without limit.
const MAX_TERMS: usize = 4096;

/// One term: a number, and its canonical units with their powers, sorted by name.
#[derive(Clone, Debug)]
struct Term {
    value: f64,
    units: Vec<(&'static str, i32)>,
}

impl Term {
    fn multiply(&self, other: &Term) -> Option<Term> {
        let mut units = self.units.clone();
        for &(unit, power) in &other.units {
            match units.binary_search_by_key(&unit, |(unit, _)| unit) {
                Ok(index) => units[index].1 = units[index].1.checked_add(power)?,
                Err(index) => units.insert(index, (unit, power)),
            }
        }
        units.retain(|(_, power)| *power != 0);
        Some(Term {
            value: self.value * other.value,
            units,
        })
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#create-a-type-from-a-unit-map>
    fn numeric_type(&self) -> Option<NumericType> {
        let mut numeric_type = NumericType::default();
        for (unit, power) in &self.units {
            let mut factor = Unit::find(unit)?.numeric_type();
            for of_factor in &mut factor.powers {
                *of_factor = of_factor.checked_mul(*power)?;
            }
            numeric_type = numeric_type.multiply(&factor)?;
        }
        Some(numeric_type)
    }

    /// The unit of this, if it is no product of several.
    fn unit(&self) -> Option<Unit> {
        match *self.units {
            [] => Unit::find("number"),
            [(unit, 1)] => Unit::find(unit),
            _ => None,
        }
    }
}

/// <https://drafts.css-houdini.org/css-typed-om-1/#sum-value>
#[derive(Clone, Debug)]
pub(crate) struct SumValue(Vec<Term>);

impl SumValue {
    pub(crate) fn of_unit(value: f64, unit: &str) -> Option<SumValue> {
        let unit = Unit::find(unit)?;
        Some(SumValue(vec![Term {
            value: value * unit.factor,
            units: match unit.base {
                Some(_) => vec![(unit.canonical, 1)],
                None => vec![],
            },
        }]))
    }

    pub(crate) fn sum(values: Vec<SumValue>) -> Option<SumValue> {
        let mut terms: Vec<Term> = vec![];
        for term in values.into_iter().flat_map(|value| value.0) {
            if let Some(found) = terms.iter_mut().find(|found| found.units == term.units) {
                found.value += term.value;
            } else if terms.len() == MAX_TERMS {
                return None;
            } else {
                terms.push(term);
            }
        }
        let mut types = terms.iter().map(Term::numeric_type);
        let first = types.next()??;
        types.try_fold(first, |all, next| all.add(&next?))?;
        Some(SumValue(terms))
    }

    pub(crate) fn product(values: Vec<SumValue>) -> Option<SumValue> {
        let mut terms = vec![Term {
            value: 1.,
            units: vec![],
        }];
        for value in values {
            if terms.len().checked_mul(value.0.len())? > MAX_TERMS {
                return None;
            }
            terms = terms
                .iter()
                .flat_map(|one| value.0.iter().map(|two| one.multiply(two)))
                .collect::<Option<_>>()?;
        }
        Some(SumValue(terms))
    }

    pub(crate) fn negate(mut self) -> SumValue {
        for term in &mut self.0 {
            term.value = -term.value;
        }
        self
    }

    pub(crate) fn invert(mut self) -> Option<SumValue> {
        let [term] = &mut *self.0 else { return None };
        term.value = 1. / term.value;
        for (_, power) in &mut term.units {
            *power = power.checked_neg()?;
        }
        Some(self)
    }

    /// Takes one of several values, each of which has to be one term of the same units.
    pub(crate) fn choose(
        values: Vec<SumValue>,
        choose: impl Fn(f64, f64) -> f64,
    ) -> Option<SumValue> {
        let mut terms = values
            .into_iter()
            .map(|value| match <[Term; 1]>::try_from(value.0) {
                Ok([term]) => Some(term),
                Err(_) => None,
            });
        let mut chosen = terms.next()??;
        for term in terms {
            let term = term?;
            if term.units != chosen.units {
                return None;
            }
            chosen.value = choose(chosen.value, term.value);
        }
        Some(SumValue(vec![chosen]))
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssnumericvalue-to>
    pub(crate) fn to_unit(&self, unit: &Unit) -> Option<f64> {
        let [term] = &*self.0 else { return None };
        term.unit()?.convert(term.value, unit)
    }

    /// <https://drafts.css-houdini.org/css-typed-om-1/#dom-cssnumericvalue-tosum>
    pub(crate) fn to_units(&self, units: &[Unit]) -> Option<Vec<(f64, &'static str)>> {
        let mut values = self
            .0
            .iter()
            .map(|term| Some((term.value, term.unit()?)))
            .collect::<Option<Vec<_>>>()?;
        if units.is_empty() {
            values.sort_by_key(|(_, unit)| unit.name);
            return Some(
                values
                    .into_iter()
                    .map(|(value, unit)| (value, unit.name))
                    .collect(),
            );
        }
        let mut result = vec![];
        for unit in units {
            let mut total = 0.;
            values.retain(|(value, from)| match from.convert(*value, unit) {
                Some(converted) => {
                    total += converted;
                    false
                },
                None => true,
            });
            result.push((total, unit.name));
        }
        values.is_empty().then_some(result)
    }
}
