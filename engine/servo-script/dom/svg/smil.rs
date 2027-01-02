/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: what the attributes of SVG's animation elements mean, such as `<animate>`: when an
//! animation runs, and which value it has then. Nothing here knows of the document.
//!
//! <https://svgwg.org/specs/animations/>

use kurbo::{BezPath, ParamCurve, ParamCurveArclen, ParamCurveDeriv, PathSeg, Point};

/// How exact lengths along a path are.
const ACCURACY: f64 = 1e-3;

/// When something begins or ends, as an attribute says it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Moment {
    /// Seconds after the beginning of the drawing.
    At(f64),
    /// Seconds after another animation begins or ends.
    With {
        id: String,
        is_end: bool,
        offset: f64,
    },
    /// Seconds after an event at the element with the id, or at the one that is animated.
    Event {
        id: Option<String>,
        name: String,
        offset: f64,
    },
}

/// Reads a number of seconds, such as `1.5`, `200ms`, `2min` or `01:30`.
pub(crate) fn clock_value(text: &str) -> Option<f64> {
    let text = text.trim();
    if text.contains(':') {
        let mut seconds = 0.;
        for part in text.split(':') {
            if !part.starts_with(|first: char| first.is_ascii_digit()) {
                return None;
            }
            seconds = seconds * 60. + part.parse::<f64>().ok()?;
        }
        return Some(seconds);
    }
    let (number, factor) = [("ms", 0.001), ("min", 60.), ("h", 3600.), ("s", 1.)]
        .into_iter()
        .find_map(|(unit, factor)| Some((text.strip_suffix(unit)?, factor)))
        .unwrap_or((text, 1.));
    if !number.starts_with(|first: char| first.is_ascii_digit() || first == '.') {
        return None;
    }
    Some(number.parse::<f64>().ok()? * factor)
}

fn signed_clock_value(text: &str) -> Option<f64> {
    let text = text.trim();
    match text.strip_prefix('-') {
        Some(rest) => Some(-clock_value(rest)?),
        None => clock_value(text.strip_prefix('+').unwrap_or(text)),
    }
}

/// Reads `begin` or `end`. What is not understood, and `indefinite`, is left out.
pub(crate) fn moments(text: &str) -> Vec<Moment> {
    text.split(';').filter_map(moment).collect()
}

fn moment(text: &str) -> Option<Moment> {
    let text = text.trim();
    if text.is_empty() || text == "indefinite" {
        return None;
    }
    if let Some(offset) = signed_clock_value(text) {
        return Some(Moment::At(offset));
    }
    // The offset begins at the last sign that a number follows. Ids can have signs too.
    let (what, offset) = text
        .rmatch_indices(['+', '-'])
        .find_map(|(at, _)| Some((&text[..at], signed_clock_value(&text[at..])?)))
        .unwrap_or((text, 0.));
    let what = what.trim();
    let (id, name) = match what.rsplit_once('.') {
        Some((id, name)) => (Some(id.replace('\\', "")), name),
        None => (None, what),
    };
    match (id, name) {
        (Some(id), "begin" | "end") => Some(Moment::With {
            id,
            is_end: name == "end",
            offset,
        }),
        (id, name)
            if !name.is_empty() &&
                // As in `repeat(3)`, for the third time.
                name.strip_prefix("repeat(")
                    .and_then(|name| name.strip_suffix(')'))
                    .unwrap_or(name)
                    .chars()
                    .all(|letter| letter.is_ascii_alphanumeric()) =>
        {
            Some(Moment::Event {
                id,
                name: name.to_owned(),
                offset,
            })
        },
        _ => None,
    }
}

/// Whether an animation can begin again.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum Restart {
    #[default]
    Always,
    WhenNotActive,
    Never,
}

/// The attributes about time.
#[derive(Clone, Debug, Default)]
pub(crate) struct Timing {
    pub begin: Vec<Moment>,
    pub end: Vec<Moment>,
    /// Whether there is an `end`, even if it has no time yet.
    pub has_end: bool,
    /// The length of one repetition, if there is an end to it.
    pub duration: Option<f64>,
    pub repeat_count: Option<f64>,
    pub repeat_duration: Option<f64>,
    pub min: f64,
    pub max: Option<f64>,
    pub restart: Restart,
    /// Whether the last value stays.
    pub freezes: bool,
}

/// When an animation runs, in seconds after the beginning of the drawing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Interval {
    pub begin: f64,
    pub end: f64,
}

impl Timing {
    pub(crate) fn new<'a>(attribute: impl Fn(&str) -> Option<&'a str>) -> Self {
        let count_or_time = |name: &str, read: fn(&str) -> Option<f64>| {
            let value = attribute(name)?.trim();
            if value == "indefinite" {
                return Some(f64::INFINITY);
            }
            read(value).filter(|value| *value > 0.)
        };
        let end = attribute("end");
        Self {
            begin: match attribute("begin") {
                Some(begin) => moments(begin),
                None => vec![Moment::At(0.)],
            },
            end: end.map(moments).unwrap_or_default(),
            has_end: end.is_some_and(|end| !end.trim().is_empty()),
            duration: count_or_time("dur", clock_value).filter(|duration| duration.is_finite()),
            repeat_count: count_or_time("repeatCount", |value| value.parse().ok()),
            repeat_duration: count_or_time("repeatDur", clock_value),
            min: attribute("min").and_then(clock_value).unwrap_or_default(),
            max: attribute("max")
                .and_then(clock_value)
                .filter(|max| *max > 0.),
            restart: match attribute("restart").map(str::trim) {
                Some("whenNotActive") => Restart::WhenNotActive,
                Some("never") => Restart::Never,
                _ => Restart::Always,
            },
            freezes: attribute("fill").is_some_and(|fill| fill.trim() == "freeze"),
        }
    }

    /// <https://www.w3.org/TR/SMIL3/smil-timing.html#q82>
    fn active_duration(&self) -> f64 {
        let duration = self.duration.unwrap_or(f64::INFINITY);
        let active = match (self.repeat_count, self.repeat_duration) {
            (None, None) => duration,
            (Some(count), None) => duration * count,
            (None, Some(whole)) => whole,
            (Some(count), Some(whole)) => whole.min(duration * count),
        };
        let max = self.max.filter(|max| *max >= self.min);
        active.min(max.unwrap_or(f64::INFINITY)).max(self.min)
    }

    /// The interval that begins at `begin`. `ends` are the times that `end` stands for, in order.
    pub(crate) fn interval(&self, begin: f64, ends: &[f64]) -> Option<Interval> {
        let mut end = begin + self.active_duration();
        if self.has_end {
            match ends.iter().find(|end| **end >= begin) {
                Some(limit) => end = end.min(*limit),
                // All of them are over, and none will come.
                None if !ends.is_empty() &&
                    self.end
                        .iter()
                        .all(|moment| matches!(moment, Moment::At(_))) =>
                {
                    return None;
                },
                None => {},
            }
        }
        Some(Interval { begin, end })
    }

    /// The first interval that begins at or after `earliest` and ends after it. `begins` and
    /// `ends` are in order.
    pub(crate) fn next_interval(
        &self,
        begins: &[f64],
        ends: &[f64],
        previous: Option<Interval>,
    ) -> Option<Interval> {
        if previous.is_some() && self.restart == Restart::Never {
            return None;
        }
        begins
            .iter()
            .filter(|begin| match previous {
                // One without any length must not come again and again.
                Some(previous) => {
                    **begin > previous.end ||
                        **begin == previous.end && previous.begin < previous.end
                },
                None => true,
            })
            .filter_map(|begin| self.interval(*begin, ends))
            .find(|interval| previous.is_some() || interval.end > 0. || interval.begin >= 0.)
    }

    /// Which repetition this is after some seconds, and how much of it is over, from 0 to 1.
    pub(crate) fn progress(&self, elapsed: f64, is_over: bool) -> (f64, f64) {
        let Some(duration) = self.duration else {
            return (0., 0.);
        };
        let repetitions = elapsed.max(0.) / duration;
        let whole = repetitions.floor();
        if is_over && whole > 0. && repetitions - whole < 1e-9 {
            return (whole - 1., 1.);
        }
        (whole, repetitions - whole)
    }
}

/// How values follow each other.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum Pace {
    #[default]
    Linear,
    Discrete,
    Paced,
    Spline,
}

/// The attributes about values.
#[derive(Clone, Debug, Default)]
pub(crate) struct Values {
    values: Vec<String>,
    key_times: Vec<f64>,
    splines: Vec<[f64; 4]>,
    pace: Pace,
    /// Whether the values are added to what the element has without them.
    pub is_added: bool,
    /// Whether each repetition goes on from the last one.
    accumulates: bool,
    /// For `to` alone: the element's own value comes first.
    starts_at_base: bool,
}

fn list_of_numbers(text: &str) -> Option<Vec<f64>> {
    text.split([' ', ',', '\t', '\n', '\r'])
        .filter(|part| !part.is_empty())
        .map(|part| part.parse().ok())
        .collect()
}

/// Reads `keyTimes` or `keyPoints`.
fn list_of_shares(text: &str) -> Option<Vec<f64>> {
    text.split(';')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(|part| part.parse().ok().filter(|share| (0. ..=1.).contains(share)))
        .collect()
}

impl Values {
    /// `None` if the attributes contradict each other or say nothing. `is_set` is about `<set>`.
    pub(crate) fn new<'a>(
        attribute: impl Fn(&str) -> Option<&'a str>,
        is_set: bool,
        default_pace: Pace,
    ) -> Option<Self> {
        if is_set {
            return Some(Self {
                values: vec![attribute("to")?.trim().to_owned()],
                pace: Pace::Discrete,
                ..Default::default()
            });
        }
        let mut result = Self {
            pace: match attribute("calcMode").map(str::trim) {
                Some("discrete") => Pace::Discrete,
                Some("linear") => Pace::Linear,
                Some("paced") => Pace::Paced,
                Some("spline") => Pace::Spline,
                _ => default_pace,
            },
            is_added: attribute("additive").is_some_and(|value| value.trim() == "sum"),
            accumulates: attribute("accumulate").is_some_and(|value| value.trim() == "sum"),
            ..Default::default()
        };
        if let Some(values) = attribute("values") {
            result.values = values
                .split(';')
                .map(|value| value.trim().to_owned())
                .collect();
            if result.values.last().is_some_and(String::is_empty) {
                result.values.pop();
            }
        } else {
            let get = |name| attribute(name).map(|value: &str| value.trim().to_owned());
            result.values = match (get("from"), get("to"), get("by")) {
                (Some(from), Some(to), _) => vec![from, to],
                (Some(from), None, Some(by)) => {
                    let to = add(&from, &by)?;
                    vec![from, to]
                },
                (None, Some(to), _) => {
                    result.starts_at_base = true;
                    result.is_added = false;
                    result.accumulates = false;
                    vec![to]
                },
                (None, None, Some(by)) => {
                    result.is_added = true;
                    vec![zero_of(&by), by]
                },
                _ => return None,
            };
        }
        let count = result.values.len() + usize::from(result.starts_at_base);
        if result.values.is_empty() {
            return None;
        }

        if let Some(times) = attribute("keyTimes").filter(|_| result.pace != Pace::Paced) {
            let times = list_of_shares(times)?;
            let is_right = times.len() == count &&
                times[0] == 0. &&
                times.is_sorted() &&
                (result.pace == Pace::Discrete || times.last() == Some(&1.) || count == 1);
            if !is_right {
                return None;
            }
            result.key_times = times;
        }
        if result.pace == Pace::Spline {
            result.splines = attribute("keySplines")?
                .split(';')
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .map(|part| {
                    let numbers: [f64; 4] = list_of_numbers(part)?.try_into().ok()?;
                    numbers
                        .iter()
                        .all(|number| (0. ..=1.).contains(number))
                        .then_some(numbers)
                })
                .collect::<Option<_>>()?;
            if result.splines.len() + 1 != count {
                return None;
            }
        }
        Some(result)
    }

    /// For a path: there are no values, but as many steps as `keyPoints` has.
    /// `corners` knows where the segments of the path end, for motions that jump between these.
    pub(crate) fn along_path<'a>(
        attribute: impl Fn(&str) -> Option<&'a str>,
        corners: impl FnOnce() -> Vec<f64>,
    ) -> Option<Self> {
        let points = attribute("keyPoints")
            .and_then(list_of_shares)
            .filter(|points| !points.is_empty())
            .or_else(|| (attribute("calcMode").map(str::trim) == Some("discrete")).then(corners));
        let has_points = points.is_some();
        let values = points
            .unwrap_or_else(|| vec![0., 1.])
            .iter()
            .map(|point| point.to_string())
            .collect::<Vec<_>>()
            .join(";");
        Self::new(
            |name| match name {
                "values" => Some(&values),
                "from" | "to" | "by" | "accumulate" => None,
                // Without points, equal steps are the same pace everywhere.
                "calcMode" if !has_points && attribute(name).is_none() => Some("linear"),
                "calcMode" if attribute(name).map(str::trim) == Some("paced") => Some("linear"),
                name => attribute(name),
            },
            false,
            Pace::Linear,
        )
    }

    /// Writes all values in the same way, so that there is something between each two.
    pub(crate) fn normalize(&mut self, how: impl Fn(&str) -> String) {
        for value in &mut self.values {
            *value = how(value);
        }
    }

    /// The value after a part of a repetition. `base` is what the element has without animation.
    pub(crate) fn at(
        &self,
        (repetition, progress): (f64, f64),
        base: Option<&str>,
    ) -> Option<String> {
        let mut values: Vec<&str> = self.values.iter().map(String::as_str).collect();
        if self.starts_at_base {
            values.insert(0, base?);
        }
        let last = values.len() - 1;
        let mut result = if last == 0 {
            values[0].to_owned()
        } else if self.pace == Pace::Discrete {
            let index = if self.key_times.is_empty() {
                ((progress * values.len() as f64) as usize).min(last)
            } else {
                self.key_times
                    .partition_point(|time| *time <= progress)
                    .saturating_sub(1)
            };
            values[index].to_owned()
        } else {
            let paces;
            let times = if self.pace == Pace::Paced {
                paces = paced_times(&values);
                &paces
            } else {
                &self.key_times
            };
            let (index, mut share) = if times.is_empty() {
                let place = progress * last as f64;
                let index = (place as usize).min(last - 1);
                (index, place - index as f64)
            } else {
                let index = times
                    .partition_point(|time| *time <= progress)
                    .saturating_sub(1)
                    .min(last - 1);
                let length = times[index + 1] - times[index];
                let share = match length > 0. {
                    true => ((progress - times[index]) / length).clamp(0., 1.),
                    false => 1.,
                };
                (index, share)
            };
            if let Some([x1, y1, x2, y2]) = self.splines.get(index) {
                share = spline(*x1, *y1, *x2, *y2, share);
            }
            mix(values[index], values[index + 1], share).unwrap_or_else(|| {
                let value = if share < 0.5 { index } else { index + 1 };
                values[value].to_owned()
            })
        };
        if self.accumulates &&
            repetition > 0. &&
            let Some(times) = scale(values[last], repetition) &&
            let Some(sum) = add(&times, &result)
        {
            result = sum;
        }
        Some(result)
    }
}

/// Times that make the way between the values equally fast everywhere.
fn paced_times(values: &[&str]) -> Vec<f64> {
    let mut lengths = vec![0.];
    for pair in values.windows(2) {
        let Some(distance) = distance(pair[0], pair[1]) else {
            return Vec::new();
        };
        lengths.push(lengths.last().unwrap() + distance);
    }
    let whole = *lengths.last().unwrap();
    if whole <= 0. {
        return Vec::new();
    }
    lengths.iter().map(|length| length / whole).collect()
}

/// <https://www.w3.org/TR/css-easing-1/#cubic-bezier-algo>
fn spline(x1: f64, y1: f64, x2: f64, y2: f64, x: f64) -> f64 {
    let curve = |a: f64, b: f64, t: f64| {
        let rest = 1. - t;
        3. * rest * rest * t * a + 3. * rest * t * t * b + t * t * t
    };
    let (mut low, mut high) = (0., 1.);
    for _ in 0..40 {
        let middle = (low + high) / 2.;
        if curve(x1, x2, middle) < x {
            low = middle;
        } else {
            high = middle;
        }
    }
    curve(y1, y2, (low + high) / 2.)
}

/// A piece of a value.
#[derive(Clone, Debug, PartialEq)]
enum Piece<'a> {
    Number(f64),
    /// Units, commands of a path, names of functions and the like.
    Text(&'a str),
}

/// Cuts a value into numbers and what is between them. Blanks and commas do not count.
fn pieces(value: &str) -> Vec<Piece<'_>> {
    let bytes = value.as_bytes();
    let mut pieces = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at].is_ascii_whitespace() || bytes[at] == b',' {
            at += 1;
            continue;
        }
        let start = at;
        let digits = |mut at: usize| {
            while bytes.get(at).is_some_and(u8::is_ascii_digit) {
                at += 1;
            }
            at
        };
        let mut end = start + usize::from(matches!(bytes[start], b'+' | b'-'));
        let whole = digits(end);
        let mut has_digits = whole > end;
        end = whole;
        if bytes.get(end) == Some(&b'.') {
            let fraction = digits(end + 1);
            has_digits |= fraction > end + 1;
            end = fraction;
        }
        if has_digits {
            if matches!(bytes.get(end), Some(b'e' | b'E')) {
                let sign = usize::from(matches!(bytes.get(end + 1), Some(b'+' | b'-')));
                let exponent = digits(end + 1 + sign);
                if exponent > end + 1 + sign {
                    end = exponent;
                }
            }
            if let Ok(number) = value[start..end].parse() {
                pieces.push(Piece::Number(number));
                at = end;
                continue;
            }
        }
        at += 1;
        while at < bytes.len() &&
            !bytes[at].is_ascii_digit() &&
            !bytes[at].is_ascii_whitespace() &&
            !matches!(bytes[at], b',' | b'.' | b'+' | b'-')
        {
            at += 1;
        }
        // Only at the borders of letters: all that was looked for is ASCII.
        pieces.push(Piece::Text(&value[start..at]));
    }
    pieces
}

/// Writes numbers again, with the text around them that they had.
fn join(pieces: &[Piece<'_>], numbers: impl IntoIterator<Item = f64>) -> String {
    let mut numbers = numbers.into_iter();
    let mut text = String::new();
    let mut follows_number = false;
    for piece in pieces {
        match piece {
            Piece::Number(_) => {
                if !text.is_empty() && !text.ends_with(['(', ' ']) {
                    text.push(' ');
                }
                let number = numbers.next().unwrap_or_default();
                // More digits than that only make the drawing longer.
                let rounded = (number * 1e5).round() / 1e5;
                text.push_str(&rounded.to_string());
                follows_number = true;
            },
            Piece::Text(piece) => {
                // A unit has to touch its number.
                if !follows_number && !text.is_empty() && !text.ends_with('(') {
                    text.push(' ');
                }
                text.push_str(piece);
                follows_number = false;
            },
        }
    }
    text
}

fn numbers(pieces: &[Piece<'_>]) -> Vec<f64> {
    pieces
        .iter()
        .filter_map(|piece| match piece {
            Piece::Number(number) => Some(*number),
            Piece::Text(_) => None,
        })
        .collect()
}

/// Whether two values differ only in their numbers. A zero may do without the unit.
fn are_alike(one: &[Piece<'_>], other: &[Piece<'_>]) -> bool {
    one.len() == other.len() &&
        one.iter().zip(other).all(|pair| match pair {
            (Piece::Number(_), Piece::Number(_)) => true,
            (Piece::Text(one), Piece::Text(other)) => one == other,
            _ => false,
        })
}

fn combine(one: &str, other: &str, how: impl Fn(f64, f64) -> f64) -> Option<String> {
    if let Some((one, other)) = color(one).zip(color(other)) {
        let [red, green, blue, alpha] = std::array::from_fn(|index| how(one[index], other[index]));
        return Some(format!(
            "rgba({},{},{},{})",
            red.round().clamp(0., 255.),
            green.round().clamp(0., 255.),
            blue.round().clamp(0., 255.),
            alpha.clamp(0., 1.)
        ));
    }
    let (mut first, mut second) = (pieces(one), pieces(other));
    match (first.as_slice(), second.as_slice()) {
        ([Piece::Number(0.)], [Piece::Number(_), Piece::Text(unit)]) => {
            first.push(Piece::Text(unit));
        },
        ([Piece::Number(_), Piece::Text(unit)], [Piece::Number(0.)]) => {
            second.push(Piece::Text(unit));
        },
        _ => {},
    }
    if !are_alike(&first, &second) {
        return None;
    }
    let results = numbers(&first)
        .into_iter()
        .zip(numbers(&second))
        .map(|(one, other)| how(one, other));
    let results: Vec<_> = results.collect();
    (!results.is_empty() || one == other).then(|| join(&first, results))
}

/// A value between two others. `None` if there is nothing between them.
pub(crate) fn mix(from: &str, to: &str, share: f64) -> Option<String> {
    if from == to {
        return Some(from.to_owned());
    }
    combine(from, to, |from, to| from + (to - from) * share)
}

pub(crate) fn add(one: &str, other: &str) -> Option<String> {
    combine(one, other, |one, other| one + other)
}

fn scale(value: &str, factor: f64) -> Option<String> {
    let pieces = pieces(value);
    let numbers = numbers(&pieces);
    (!numbers.is_empty()).then(|| join(&pieces, numbers.iter().map(|number| number * factor)))
}

fn zero_of(value: &str) -> String {
    if color(value).is_some() {
        return "rgba(0,0,0,0)".to_owned();
    }
    let pieces = pieces(value);
    let count = numbers(&pieces).len();
    join(&pieces, std::iter::repeat_n(0., count))
}

fn distance(from: &str, to: &str) -> Option<f64> {
    let differences: Vec<f64> = match color(from).zip(color(to)) {
        Some((from, to)) => from.iter().zip(to).take(3).map(|(a, b)| a - b).collect(),
        None => {
            let (from, to) = (pieces(from), pieces(to));
            if !are_alike(&from, &to) {
                return None;
            }
            numbers(&from)
                .iter()
                .zip(numbers(&to))
                .map(|(a, b)| a - b)
                .collect()
        },
    };
    Some(
        differences
            .iter()
            .map(|each| each * each)
            .sum::<f64>()
            .sqrt(),
    )
}

/// Red, green and blue to 255, and alpha to 1.
fn color(value: &str) -> Option<[f64; 4]> {
    let value = value.trim();
    if !value.starts_with(|first: char| first == '#' || first.is_ascii_alphabetic()) {
        return None;
    }
    let color: svgtypes::Color = value.parse().ok()?;
    let [red, green, blue, alpha] =
        [color.red, color.green, color.blue, color.alpha].map(f64::from);
    Some([red, green, blue, alpha / 255.])
}

/// The place on a path after a share of its length, and the direction there in degrees.
pub(crate) fn place_on_path(path: &BezPath, share: f64) -> Option<(Point, f64)> {
    let segments: Vec<PathSeg> = path.segments().collect();
    let lengths: Vec<f64> = segments
        .iter()
        .map(|segment| segment.arclen(ACCURACY))
        .collect();
    let mut rest = lengths.iter().sum::<f64>() * share.clamp(0., 1.);
    let mut last = None;
    for (segment, length) in segments.iter().zip(lengths) {
        if length <= 0. {
            continue;
        }
        let at = match rest <= length {
            true => segment.inv_arclen(rest, ACCURACY),
            false => 1.,
        };
        last = Some((segment.eval(at), direction(segment, at)));
        if rest <= length {
            break;
        }
        rest -= length;
    }
    last.or_else(|| {
        let start = path.elements().first()?.end_point()?;
        Some((start, 0.))
    })
}

/// Where the segments of a path begin and end, as shares of its length.
pub(crate) fn corners(path: &BezPath) -> Vec<f64> {
    let mut lengths = vec![0.];
    for segment in path.segments() {
        lengths.push(lengths[lengths.len() - 1] + segment.arclen(ACCURACY));
    }
    let all = lengths[lengths.len() - 1];
    if all <= 0. {
        return vec![0.];
    }
    lengths.iter().map(|length| length / all).collect()
}

fn direction(segment: &PathSeg, at: f64) -> f64 {
    let direction = match segment {
        PathSeg::Line(line) => line.p1 - line.p0,
        PathSeg::Quad(curve) => curve.deriv().eval(at).to_vec2(),
        PathSeg::Cubic(curve) => curve.deriv().eval(at).to_vec2(),
    };
    direction.atan2().to_degrees()
}

/// Writes a path so that each segment has its own letter and all numbers are apart.
pub(crate) fn plain_path(path: &str) -> Option<String> {
    use svgtypes::PathSegment::*;
    let mut text = String::new();
    for segment in svgtypes::PathParser::from(path) {
        let segment = segment.ok()?;
        text.push(segment.command() as char);
        let numbers = match segment {
            MoveTo { x, y, .. } | LineTo { x, y, .. } | SmoothQuadratic { x, y, .. } => vec![x, y],
            HorizontalLineTo { x, .. } => vec![x],
            VerticalLineTo { y, .. } => vec![y],
            #[rustfmt::skip]
            CurveTo { x1, y1, x2, y2, x, y, .. } => vec![x1, y1, x2, y2, x, y],
            SmoothCurveTo { x2, y2, x, y, .. } => vec![x2, y2, x, y],
            Quadratic { x1, y1, x, y, .. } => vec![x1, y1, x, y],
            #[rustfmt::skip]
            EllipticalArc { rx, ry, x_axis_rotation, large_arc, sweep, x, y, .. } =>
                vec![rx, ry, x_axis_rotation, large_arc.into(), sweep.into(), x, y],
            ClosePath { .. } => vec![],
        };
        for number in numbers {
            text.push_str(&format!("{number} "));
        }
    }
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of<'a>(list: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<&'a str> + 'a {
        move |name| {
            list.iter()
                .find(|(other, _)| *other == name)
                .map(|(_, value)| *value)
        }
    }

    #[test]
    fn times() {
        assert_eq!(clock_value("1.5"), Some(1.5));
        assert_eq!(clock_value("200ms"), Some(0.2));
        assert_eq!(clock_value(".5s"), Some(0.5));
        assert_eq!(clock_value("2min"), Some(120.));
        assert_eq!(clock_value("01:30"), Some(90.));
        assert_eq!(clock_value("indefinite"), None);
        let with = |id: &str, is_end, offset| Moment::With {
            id: id.into(),
            is_end,
            offset,
        };
        assert_eq!(
            moments("0; my-id.end-0.25s;a.begin + 1s;indefinite; click"),
            [
                Moment::At(0.),
                with("my-id", true, -0.25),
                with("a", false, 1.),
                Moment::Event {
                    id: None,
                    name: "click".into(),
                    offset: 0.
                },
            ]
        );
    }

    #[test]
    fn intervals() {
        let timing = Timing::new(of(&[("dur", "2s"), ("repeatCount", "3")]));
        let first = timing.next_interval(&[0.], &[], None);
        assert_eq!(first, Some(Interval { begin: 0., end: 6. }));
        assert_eq!(timing.next_interval(&[0.], &[], first), None);
        assert_eq!(
            timing.next_interval(&[0., 7.], &[], first).unwrap().begin,
            7.
        );
        assert_eq!(timing.progress(3., false), (1., 0.5));
        assert_eq!(timing.progress(6., true), (2., 1.));

        let timing = Timing::new(of(&[
            ("dur", "1s"),
            ("repeatCount", "indefinite"),
            ("begin", "-0.3s"),
        ]));
        assert_eq!(
            timing.next_interval(&[-0.3], &[], None).unwrap().end,
            f64::INFINITY
        );
        let timing = Timing::new(of(&[("dur", "5s"), ("end", "2s")]));
        assert_eq!(timing.next_interval(&[0.], &[2.], None).unwrap().end, 2.);
    }

    #[test]
    fn values() {
        let values = Values::new(of(&[("values", "0;10;20")]), false, Pace::Linear).unwrap();
        assert_eq!(values.at((0., 0.25), None).unwrap(), "5");
        assert_eq!(values.at((0., 1.), None).unwrap(), "20");
        let values = Values::new(of(&[("values", "0 12 12;360 12 12;")]), false, Pace::Linear);
        assert_eq!(values.unwrap().at((0., 0.5), None).unwrap(), "180 12 12");
        let values = Values::new(of(&[("from", "red"), ("to", "#00f")]), false, Pace::Linear);
        assert_eq!(
            values.unwrap().at((0., 0.5), None).unwrap(),
            "rgba(128,0,128,1)"
        );
        let values = Values::new(of(&[("to", "4px")]), false, Pace::Linear).unwrap();
        assert_eq!(values.at((0., 0.5), Some("0")).unwrap(), "2px");
        let values = Values::new(
            of(&[("by", "10"), ("accumulate", "sum")]),
            false,
            Pace::Linear,
        )
        .unwrap();
        assert!(values.is_added);
        assert_eq!(values.at((2., 0.5), None).unwrap(), "25");
        let discrete = [
            ("values", "a;b"),
            ("calcMode", "discrete"),
            ("keyTimes", "0;0.8"),
        ];
        let values = Values::new(of(&discrete), false, Pace::Linear).unwrap();
        assert_eq!(values.at((0., 0.7), None).unwrap(), "a");
        assert_eq!(values.at((0., 0.8), None).unwrap(), "b");
        let spline = [
            ("values", "0;1"),
            ("calcMode", "spline"),
            ("keySplines", ".42 0 .58 1"),
        ];
        let values = Values::new(of(&spline), false, Pace::Linear).unwrap();
        assert_eq!(values.at((0., 0.5), None).unwrap(), "0.5");
        assert!(values.at((0., 0.2), None).unwrap().parse::<f64>().unwrap() < 0.1);
        assert!(
            Values::new(
                of(&[("values", "0;1"), ("keyTimes", "0;.5")]),
                false,
                Pace::Linear
            )
            .is_none()
        );
        let paced = [("values", "0;1;10"), ("calcMode", "paced")];
        assert_eq!(
            Values::new(of(&paced), false, Pace::Linear)
                .unwrap()
                .at((0., 0.5), None)
                .unwrap(),
            "5"
        );
    }

    #[test]
    fn paths_of_shapes() {
        assert_eq!(
            mix("M0,0L10-5z", "M 0 0 L 20 5 z", 0.5).unwrap(),
            "M 0 0L 15 0z"
        );
        assert_eq!(mix("M0 0", "M0 0L1 1", 0.5), None);
        assert_eq!(mix("1.5.5", "2.5 1.5", 0.5).unwrap(), "2 1");
        assert_eq!(
            mix("translate(1e1)", "translate(20)", 0.5).unwrap(),
            "translate(15)"
        );
    }

    #[test]
    fn places() {
        let path = BezPath::from_svg("M0 0H10V10").unwrap();
        let (place, angle) = place_on_path(&path, 0.75).unwrap();
        assert!(
            (place.x - 10.).abs() < 1e-6 &&
                (place.y - 5.).abs() < 1e-6 &&
                (angle - 90.).abs() < 1e-6
        );
        assert_eq!(
            place_on_path(&BezPath::from_svg("M3 4").unwrap(), 0.5)
                .unwrap()
                .0,
            Point::new(3., 4.)
        );
    }
}
