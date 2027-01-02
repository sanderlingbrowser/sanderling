/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: the arithmetic of the `step` attribute. It works on the decimal digits as other
//! browsers do, because with binary fractions 0.3 is not a multiple of 0.1.

#[derive(Clone, Copy)]
pub(crate) enum StepRounding {
    Down,
    Up,
    /// To the nearest step, and up from the middle.
    Nearest,
}

/// Numbers as integers that count units of `10^-places`.
struct Units<const N: usize> {
    numbers: [i128; N],
    places: usize,
}

impl<const N: usize> Units<N> {
    /// `None` if the numbers do not fit, which only happens with extreme ones.
    fn new(numbers: [f64; N]) -> Option<Self> {
        const LIMIT: u128 = 10_u128.pow(37);
        // This is the shortest text that gives the same number, without an exponent.
        let texts = numbers.map(|number| number.to_string());
        let parts = texts
            .each_ref()
            .map(|text| text.split_once('.').unwrap_or((text, "")));
        let places = parts.iter().map(|(_, fraction)| fraction.len()).max()?;
        let mut units = [0; N];
        for (unit, (integer, fraction)) in units.iter_mut().zip(parts) {
            *unit = format!("{integer}{fraction:0<places$}")
                .parse::<i128>()
                .ok()
                .filter(|unit| unit.unsigned_abs() < LIMIT)?;
        }
        Some(Self {
            numbers: units,
            places,
        })
    }

    fn number(&self, units: i128) -> Option<f64> {
        let mut text = format!("{:0>width$}", units.unsigned_abs(), width = self.places + 1);
        text.insert(text.len() - self.places, '.');
        let number: f64 = text.parse().ok()?;
        Some(if units < 0 { -number } else { number })
    }
}

/// Whether `value` is a whole number of steps away from `base`.
pub(crate) fn is_on_step(value: f64, base: f64, step: f64) -> bool {
    match Units::new([value, base, step]) {
        Some(Units {
            numbers: [value, base, step],
            ..
        }) => (value - base) % step == 0,
        None => ((base - value) % step / value).abs() <= 1e-12,
    }
}

/// The number next to `value` that is a whole number of steps away from `base`.
pub(crate) fn round_to_step(value: f64, base: f64, step: f64, rounding: StepRounding) -> f64 {
    let exact = || {
        let units = Units::new([value, base, step])?;
        let [value, base, step] = units.numbers;
        let remainder = (value - base).rem_euclid(step);
        let below = value - remainder;
        units.number(match rounding {
            _ if remainder == 0 => value,
            StepRounding::Down => below,
            StepRounding::Nearest if remainder * 2 < step => below,
            StepRounding::Up | StepRounding::Nearest => below + step,
        })
    };
    exact().unwrap_or_else(|| {
        let steps = (value - base) / step;
        let steps = match rounding {
            StepRounding::Down => steps.floor(),
            StepRounding::Up => steps.ceil(),
            StepRounding::Nearest => (steps + 0.5).floor(),
        };
        steps * step + base
    })
}

/// `value` moved by `count` steps.
pub(crate) fn add_steps(value: f64, count: f64, step: f64) -> f64 {
    let exact = || {
        let units = Units::new([value, count, step])?;
        let [value, _, step] = units.numbers;
        units.number(step.checked_mul(count as i128)?.checked_add(value)?)
    };
    exact().unwrap_or(value + count * step)
}
