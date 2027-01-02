/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Sanderling: what `<animate>`, `<set>`, `<animateTransform>` and `<animateMotion>` have in
//! common. `drawing_animations.rs` asks them for their values.

use std::cell::RefCell;

use dom_struct::dom_struct;
use html5ever::{LocalName, Prefix, local_name, ns};
use js::context::JSContext;
use kurbo::BezPath;
use style::str::char_is_whitespace;
use stylo_dom::ElementState;

use crate::dom::bindings::codegen::Bindings::NodeBinding::NodeMethods;
use crate::dom::bindings::codegen::Bindings::SVGAnimationElementBinding::SVGAnimationElementMethods;
use crate::dom::bindings::error::{Error, Fallible};
use crate::dom::bindings::inheritance::Castable;
use crate::dom::bindings::num::Finite;
use crate::dom::bindings::root::{DomRoot, MutNullableDom};
use crate::dom::document::Document;
use crate::dom::element::attributes::storage::AttrRef;
use crate::dom::element::{AttributeMutation, Element};
use crate::dom::iterators::ShadowIncluding;
use crate::dom::node::virtualmethods::VirtualMethods;
use crate::dom::node::{BindContext, Node, NodeTraits, UnbindContext};
use crate::dom::svg::smil::{self, Interval, Moment, Pace, Restart, Timing, Values};
use crate::dom::svg::svgelement::SVGElement;
use crate::dom::svg::svgsvgelement::SVGSVGElement;
use crate::dom::svg::{geometry, inline_svg};

/// How many of the last times are kept for others that begin or end with this one.
const KEPT_INTERVALS: usize = 8;

/// The kinds of transforms that `<animateTransform>` knows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum TransformKind {
    Translate,
    Scale,
    Rotate,
    SkewX,
    SkewY,
}

impl TransformKind {
    fn name(self) -> &'static str {
        match self {
            Self::Translate => "translate",
            Self::Scale => "scale",
            Self::Rotate => "rotate",
            Self::SkewX => "skewX",
            Self::SkewY => "skewY",
        }
    }

    /// Writes all numbers that the function can have.
    fn complete(self, value: &str) -> String {
        let mut numbers: Vec<&str> = value
            .split(|c| char_is_whitespace(c) || c == ',')
            .filter(|part| !part.is_empty())
            .collect();
        match (self, numbers.len()) {
            (Self::Translate, 1) => numbers.push("0"),
            (Self::Scale, 1) => numbers.push(numbers[0]),
            (Self::Rotate, 1) => numbers.extend(["0", "0"]),
            _ => {},
        }
        numbers.join(" ")
    }
}

/// How `<animateMotion>` turns an element.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Turn {
    By(f64),
    WithPath(f64),
}

/// What an animation does to its target.
#[derive(Clone, Debug)]
enum Effect {
    Attribute(String, Values),
    Transform(String, TransformKind, Values),
    /// The values are shares of the length of the path if there is one, or points. With a path,
    /// this says whether each repetition goes on from the last one.
    Motion(Option<BezPath>, Turn, Values, bool),
}

/// A value that an animation has now.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Sample {
    pub attribute: String,
    pub value: String,
    pub is_added: bool,
}

/// The name under which the way of `<animateMotion>` is among the attributes. No attribute can
/// have it.
pub(crate) const MOTION: &str = " motion";

/// An event that scripts are told about.
#[derive(Clone, Copy, Debug, JSTraceable, MallocSizeOf, PartialEq)]
pub(crate) enum News {
    Begin,
    End,
    Repeat,
    /// A jump in time has skipped a repetition. Only other animations hear of that.
    SkippedRepeat,
}

#[derive(Default)]
struct State {
    /// What the attributes say, until one of them changes.
    timing: Option<Timing>,
    effect: Option<Option<Effect>>,
    /// Begins and ends that scripts and events have asked for.
    more_begins: Vec<f64>,
    more_ends: Vec<f64>,
    /// The time in which it runs, or will run next.
    current: Option<Interval>,
    /// The last one that is over.
    previous: Option<Interval>,
    /// The last ones that are over.
    history: Vec<Interval>,
    /// Whether scripts have heard of the begin of `current`, and the last repetition of it.
    has_begun: bool,
    repetition: f64,
}
use crate::dom::svg::svganimatedstring::SVGAnimatedString;
use crate::dom::svg::svgstringlist::SVGStringList;

#[dom_struct]
pub(crate) struct SVGAnimationElement {
    svgelement: SVGElement,
    #[no_trace]
    #[ignore_malloc_size_of = "A few numbers"]
    state: RefCell<State>,
    href: MutNullableDom<SVGAnimatedString>,
    required_extensions: MutNullableDom<SVGStringList>,
    system_language: MutNullableDom<SVGStringList>,
}

impl SVGAnimationElement {
    pub(crate) fn new_inherited(
        local_name: LocalName,
        prefix: Option<Prefix>,
        document: &Document,
    ) -> SVGAnimationElement {
        SVGAnimationElement {
            svgelement: SVGElement::new_inherited_with_state(
                ElementState::empty(),
                local_name,
                prefix,
                document,
            ),
            state: Default::default(),
            href: Default::default(),
            required_extensions: Default::default(),
            system_language: Default::default(),
        }
    }

    fn attribute(&self, name: &str) -> Option<String> {
        self.upcast::<Element>()
            .get_attribute_string_value(&LocalName::from(name))
    }

    /// The element whose attribute changes.
    pub(crate) fn target(&self, cx: &mut JSContext) -> Option<DomRoot<SVGElement>> {
        let element = self.upcast::<Element>();
        let target = match link(element) {
            Some(address) => {
                let id = address.trim().strip_prefix('#')?.to_owned();
                inline_svg::find(cx, element, &id)?
            },
            None => element.upcast::<Node>().GetParentElement()?,
        };
        DomRoot::downcast(target)
    }

    /// The outermost `<svg>`, whose clock counts.
    pub(crate) fn drawing(&self) -> Option<DomRoot<SVGSVGElement>> {
        outermost_svg(self.upcast())
    }

    /// Whether it runs, and scripts have heard of that.
    pub(crate) fn has_begun(&self) -> bool {
        self.state.borrow().has_begun
    }

    /// How often it has begun anew without a pause since it runs.
    pub(crate) fn repetition(&self) -> f64 {
        self.state.borrow().repetition
    }

    /// Begins from the start again, for a jump in time.
    pub(crate) fn rewind(&self) {
        let mut state = self.state.borrow_mut();
        state.current = None;
        state.previous = None;
        state.history.clear();
        state.has_begun = false;
        state.repetition = 0.;
    }

    fn with_timing<T>(&self, read: impl FnOnce(&Timing) -> T) -> T {
        let mut state = self.state.borrow_mut();
        let timing = state.timing.get_or_insert_with(|| {
            let element = self.upcast::<Element>();
            let names = [
                "begin",
                "end",
                "dur",
                "repeatCount",
                "repeatDur",
                "min",
                "max",
                "restart",
                "fill",
            ];
            let values = names.map(|name| {
                element
                    .get_attribute_string_value(&LocalName::from(name))
                    .map(|value| value.to_string())
            });
            Timing::new(|name| {
                let place = names.iter().position(|other| *other == name)?;
                values[place].as_deref()
            })
        });
        read(timing)
    }

    /// The events that this waits for, with the ids of their elements.
    pub(crate) fn awaited_events(&self) -> Vec<(Option<String>, String)> {
        self.with_timing(|timing| {
            timing
                .begin
                .iter()
                .chain(&timing.end)
                .filter_map(|moment| match moment {
                    Moment::Event { id, name, .. } => Some((id.clone(), name.clone())),
                    _ => None,
                })
                .collect()
        })
    }

    /// Whether this waits for other animations.
    pub(crate) fn follows_others(&self) -> bool {
        self.with_timing(|timing| {
            timing
                .begin
                .iter()
                .chain(&timing.end)
                .any(|moment| matches!(moment, Moment::With { .. }))
        })
    }

    /// Something has happened that this waits for.
    pub(crate) fn hear_of_event(&self, id: Option<&str>, name: &str, now: f64) {
        let times = |moments: &[Moment]| -> Vec<f64> {
            moments
                .iter()
                .filter_map(|moment| match moment {
                    Moment::Event {
                        id: other,
                        name: other_name,
                        offset,
                    } if other.as_deref() == id && other_name == name => Some(now + offset),
                    _ => None,
                })
                .collect()
        };
        let (begins, ends) = self.with_timing(|timing| (times(&timing.begin), times(&timing.end)));
        let mut state = self.state.borrow_mut();
        state.more_begins.extend(begins);
        // An end only counts for what runs then.
        if state.current.is_some_and(|current| current.begin <= now) {
            state.more_ends.extend(ends);
        }
    }

    /// The times at which this has begun or ended, or will.
    pub(crate) fn times(&self, is_end: bool) -> Vec<f64> {
        let state = self.state.borrow();
        state
            .history
            .iter()
            .chain(&state.current)
            .map(|interval| if is_end { interval.end } else { interval.begin })
            .filter(|time| time.is_finite())
            .collect()
    }

    /// Goes on to the time `now`. `others` knows when other animations begin or end. Returns whether
    /// something has changed for those that follow this one.
    pub(crate) fn advance(
        &self,
        now: f64,
        others: impl Fn(&str, bool) -> Vec<f64>,
        news: &mut impl FnMut(News),
    ) -> bool {
        // Before the borrow, because it may be about this one.
        let list = |moments: &[Moment], more: &[f64]| {
            let mut times = more.to_vec();
            for moment in moments {
                match moment {
                    Moment::At(time) => times.push(*time),
                    Moment::With { id, is_end, offset } => {
                        times.extend(others(id, *is_end).iter().map(|time| time + offset));
                    },
                    Moment::Event { .. } => {},
                }
            }
            times.sort_by(f64::total_cmp);
            times.dedup();
            times
        };
        let timing = self.with_timing(Timing::clone);
        let (more_begins, more_ends) = {
            let state = self.state.borrow();
            (state.more_begins.clone(), state.more_ends.clone())
        };
        let begins = list(&timing.begin, &more_begins);
        let ends = list(&timing.end, &more_ends);

        let mut state = self.state.borrow_mut();
        let state = &mut *state;
        let before = (state.current, state.previous);
        match state.current {
            Some(current) if current.begin <= now => {
                if let Some(interval) = timing.interval(current.begin, &ends) {
                    state.current = Some(interval);
                }
                let end = state.current.map_or(now, |current| current.end);
                if timing.restart == Restart::Always &&
                    let Some(begin) = begins
                        .iter()
                        .find(|begin| **begin > current.begin && **begin < end && **begin <= now)
                {
                    state.current = Some(Interval {
                        begin: current.begin,
                        end: *begin,
                    });
                }
            },
            // One in the future may be another one by now.
            _ => state.current = timing.next_interval(&begins, &ends, state.previous),
        }

        if let Some(current) = state.current &&
            current.begin <= now
        {
            if !state.has_begun {
                state.has_begun = true;
                state.repetition = 0.;
                news(News::Begin);
            }
            if current.end <= now {
                news(News::End);
                state.has_begun = false;
                state.previous = Some(current);
                state.history.push(current);
                if state.history.len() > KEPT_INTERVALS {
                    state.history.remove(0);
                }
                // Those that are over are never asked for again.
                state.more_begins.retain(|begin| *begin >= current.end);
                state.more_ends.retain(|end| *end > current.end);
                state.current = None;
                return true;
            }
            let (repetition, _) = timing.progress(now - current.begin, false);
            if repetition > state.repetition {
                state.repetition = repetition;
                news(News::Repeat);
            }
        }
        before != (state.current, state.previous)
    }

    /// Whether the picture can change without anything else happening.
    pub(crate) fn needs_ticks(&self, now: f64) -> bool {
        let Some(current) = self.state.borrow().current else {
            return false;
        };
        current.begin > now ||
            current.end.is_finite() ||
            self.with_timing(|timing| timing.duration.is_some()) && !self.is_set()
    }

    fn is_set(&self) -> bool {
        &**self.upcast::<Element>().local_name() == "set"
    }

    /// When the effect that there is now began, and the value that it has. `base` knows what the
    /// target has without animations.
    pub(crate) fn sample(
        &self,
        cx: &mut JSContext,
        now: f64,
        base: impl FnOnce(&str) -> Option<String>,
    ) -> Option<(f64, Sample)> {
        let (interval, is_over) = {
            let state = self.state.borrow();
            match (state.current, state.previous) {
                (Some(current), _) if current.begin <= now => (current, false),
                (_, Some(previous)) => (previous, true),
                _ => return None,
            }
        };
        let (freezes, progress) = self.with_timing(|timing| {
            let elapsed = now.min(interval.end) - interval.begin;
            (timing.freezes, timing.progress(elapsed, is_over))
        });
        if is_over && !freezes {
            return None;
        }
        let known = self.state.borrow().effect.clone();
        let effect = match known {
            Some(effect) => effect,
            None => {
                let effect = self.read_effect(cx);
                self.state.borrow_mut().effect = Some(effect.clone());
                effect
            },
        };
        let sample = match effect? {
            Effect::Attribute(attribute, values) => Sample {
                value: values.at(progress, base(&attribute).as_deref())?,
                attribute,
                is_added: values.is_added,
            },
            Effect::Transform(attribute, kind, values) => {
                let nothing = match kind {
                    TransformKind::Scale => "1 1",
                    TransformKind::Translate => "0 0",
                    TransformKind::Rotate => "0 0 0",
                    _ => "0",
                };
                let value = values.at(progress, Some(nothing))?;
                Sample {
                    value: format!("{}({value})", kind.name()),
                    attribute,
                    is_added: values.is_added,
                }
            },
            Effect::Motion(path, turn, values, accumulates) => Sample {
                attribute: MOTION.to_owned(),
                value: motion(path.as_ref(), turn, &values, accumulates, progress)?,
                is_added: values.is_added,
            },
        };
        Some((interval.begin, sample))
    }

    fn read_effect(&self, cx: &mut JSContext) -> Option<Effect> {
        let element = self.upcast::<Element>();
        let names = [
            "values",
            "from",
            "to",
            "by",
            "calcMode",
            "additive",
            "accumulate",
            "keyTimes",
            "keySplines",
            "keyPoints",
        ];
        let texts = names.map(|name| self.attribute(name));
        let get = |name: &str| {
            let place = names.iter().position(|other| *other == name)?;
            texts[place].as_deref()
        };
        let name = || {
            let name = self.attribute("attributeName")?;
            let name = name.trim();
            Some(name.strip_prefix("xlink:").unwrap_or(name).to_owned())
        };
        match &**element.local_name() {
            "animateTransform" => {
                let kind = match self.attribute("type").as_deref().map(str::trim) {
                    Some("scale") => TransformKind::Scale,
                    Some("rotate") => TransformKind::Rotate,
                    Some("skewX") => TransformKind::SkewX,
                    Some("skewY") => TransformKind::SkewY,
                    _ => TransformKind::Translate,
                };
                let mut values = Values::new(get, false, Pace::Linear)?;
                values.normalize(|value| kind.complete(value));
                let name = name().unwrap_or_else(|| "transform".to_owned());
                Some(Effect::Transform(name, kind, values))
            },
            "animateMotion" => {
                let turn = match self.attribute("rotate").as_deref().map(str::trim) {
                    Some("auto") => Turn::WithPath(0.),
                    Some("auto-reverse") => Turn::WithPath(180.),
                    Some(angle) => Turn::By(angle.parse().unwrap_or_default()),
                    None => Turn::By(0.),
                };
                let other = element
                    .upcast::<Node>()
                    .children()
                    .filter_map(DomRoot::downcast::<Element>)
                    .find(|child| &**child.local_name() == "mpath")
                    .and_then(|child| link(&child));
                let path = match other {
                    Some(address) => {
                        let id = address.trim().strip_prefix('#')?.to_owned();
                        let path = inline_svg::find(cx, element, &id)?;
                        match &**path.local_name() {
                            "path" => {
                                let path = path.get_attribute_string_value(&local_name!("d"))?;
                                Some(geometry::path_outline(&path))
                            },
                            _ => Some(geometry::outline_of(cx, &path)),
                        }
                    },
                    None => self
                        .attribute("path")
                        .map(|path| geometry::path_outline(&path)),
                };
                Some(match path {
                    Some(path) => {
                        let values = Values::along_path(get, || smil::corners(&path))?;
                        let accumulates = get("accumulate").map(str::trim) == Some("sum");
                        Effect::Motion(Some(path), turn, values, accumulates)
                    },
                    None => {
                        let mut values = Values::new(get, false, Pace::Paced)?;
                        values.normalize(|value| TransformKind::Translate.complete(value));
                        Effect::Motion(None, turn, values, false)
                    },
                })
            },
            _ => {
                let mut values = Values::new(get, self.is_set(), Pace::Linear)?;
                let name = name().filter(|name| !name.is_empty())?;
                if name == "transform" {
                    // Only the element for it can animate that.
                    return None;
                }
                if name == "d" {
                    // Paths with the same meaning are alike then.
                    values.normalize(|value| {
                        smil::plain_path(value).unwrap_or_else(|| value.to_owned())
                    });
                }
                Some(Effect::Attribute(name, values))
            },
        }
    }

    /// Something was changed, or this is new.
    fn wake(&self) {
        self.owner_document()
            .animation_manager()
            .drawings()
            .wake(&self.owner_window());
    }

    /// The time of the drawing, brought up to date.
    fn now(&self) -> f64 {
        self.drawing().map_or(0., |svg| svg.drawing_time())
    }

    fn add_time(&self, offset: f64, is_end: bool) {
        let now = self.now();
        {
            let mut state = self.state.borrow_mut();
            if is_end {
                if state.current.is_some_and(|current| current.begin <= now) {
                    state.more_ends.push(now + offset);
                }
            } else {
                state.more_begins.push(now + offset);
            }
        }
        if is_end {
            self.with_timing(|_| ());
            // Without the attribute, `end` has no meaning yet.
            if let Some(timing) = &mut self.state.borrow_mut().timing {
                timing.has_end = true;
            }
        }
        self.wake();
    }
}

fn link(element: &Element) -> Option<String> {
    element
        .get_attribute_string_value(&local_name!("href"))
        .or_else(|| {
            element.get_attribute_string_value_with_namespace(&ns!(xlink), &local_name!("href"))
        })
        .map(|value| value.to_string())
}

pub(crate) fn outermost_svg(node: &Node) -> Option<DomRoot<SVGSVGElement>> {
    node.inclusive_ancestors(ShadowIncluding::No)
        .take_while(|ancestor| {
            ancestor
                .downcast::<Element>()
                .is_some_and(Element::is_svg_element)
        })
        .filter_map(DomRoot::downcast::<SVGSVGElement>)
        .last()
}

/// The transform for a place on the way of `<animateMotion>`.
fn motion(
    path: Option<&BezPath>,
    turn: Turn,
    values: &Values,
    accumulates: bool,
    progress: (f64, f64),
) -> Option<String> {
    let (x, y, angle) = match path {
        Some(path) => {
            let place = |progress| {
                let share = values.at(progress, None)?.parse().ok()?;
                smil::place_on_path(path, share)
            };
            let (mut at, angle) = place(progress)?;
            if accumulates && progress.0 > 0. {
                let (end, _) = place((0., 1.))?;
                at.x += end.x * progress.0;
                at.y += end.y * progress.0;
            }
            (at.x, at.y, angle)
        },
        None => {
            let place = |share: f64| {
                let value = values.at((progress.0, share), Some("0 0"))?;
                let (x, y) = value.split_once(' ')?;
                Some((x.parse::<f64>().ok()?, y.parse::<f64>().ok()?))
            };
            let (x, y) = place(progress.1)?;
            let before = place((progress.1 - 1e-3).max(0.))?;
            let after = place((progress.1 + 1e-3).min(1.))?;
            let angle = (after.1 - before.1).atan2(after.0 - before.0).to_degrees();
            (x, y, angle)
        },
    };
    let angle = match turn {
        Turn::By(angle) => angle,
        Turn::WithPath(more) => angle + more,
    };
    Some(match angle {
        0. => format!("translate({x} {y})"),
        _ => format!("translate({x} {y}) rotate({angle})"),
    })
}

impl SVGAnimationElementMethods<crate::DomTypeHolder> for SVGAnimationElement {
    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAnimationElement__href>
    fn Href(&self, cx: &mut JSContext) -> DomRoot<SVGAnimatedString> {
        self.href
            .or_init(|| SVGAnimatedString::new(cx, self.upcast(), local_name!("href")))
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAnimationElement__requiredExtensions>
    fn RequiredExtensions(&self, cx: &mut JSContext) -> DomRoot<SVGStringList> {
        self.required_extensions
            .or_init(|| SVGStringList::new(cx, self.upcast(), LocalName::from("requiredExtensions"), false))
    }

    /// <https://svgwg.org/svg2-draft/types.html#__svg__SVGAnimationElement__systemLanguage>
    fn SystemLanguage(&self, cx: &mut JSContext) -> DomRoot<SVGStringList> {
        self.system_language
            .or_init(|| SVGStringList::new(cx, self.upcast(), LocalName::from("systemLanguage"), true))
    }

    /// <https://svgwg.org/specs/animations/#__svg__SVGAnimationElement__targetElement>
    fn GetTargetElement(&self, cx: &mut JSContext) -> Option<DomRoot<SVGElement>> {
        self.target(cx)
    }

    // <https://svgwg.org/specs/animations/#__svg__SVGAnimationElement__onbegin>
    event_handler!(beginEvent, GetOnbegin, SetOnbegin);

    // <https://svgwg.org/specs/animations/#__svg__SVGAnimationElement__onend>
    event_handler!(endEvent, GetOnend, SetOnend);

    // <https://svgwg.org/specs/animations/#__svg__SVGAnimationElement__onrepeat>
    event_handler!(repeatEvent, GetOnrepeat, SetOnrepeat);

    /// <https://svgwg.org/specs/animations/#__svg__SVGAnimationElement__getStartTime>
    fn GetStartTime(&self) -> Fallible<Finite<f32>> {
        self.state
            .borrow()
            .current
            .and_then(|current| Finite::new(current.begin as f32))
            .ok_or_else(|| Error::InvalidState(Some("The animation does not run".into())))
    }

    /// <https://svgwg.org/specs/animations/#__svg__SVGAnimationElement__getCurrentTime>
    fn GetCurrentTime(&self) -> Finite<f32> {
        Finite::new(self.now() as f32).unwrap_or_default()
    }

    /// <https://svgwg.org/specs/animations/#__svg__SVGAnimationElement__getSimpleDuration>
    fn GetSimpleDuration(&self) -> Fallible<Finite<f32>> {
        self.with_timing(|timing| timing.duration)
            .and_then(|duration| Finite::new(duration as f32))
            .ok_or_else(|| Error::NotSupported(Some("The animation has no duration".into())))
    }

    /// <https://svgwg.org/specs/animations/#__svg__SVGAnimationElement__beginElement>
    fn BeginElement(&self) {
        self.add_time(0., false);
    }

    /// <https://svgwg.org/specs/animations/#__svg__SVGAnimationElement__beginElementAt>
    fn BeginElementAt(&self, offset: Finite<f32>) {
        self.add_time((*offset).into(), false);
    }

    /// <https://svgwg.org/specs/animations/#__svg__SVGAnimationElement__endElement>
    fn EndElement(&self) {
        self.add_time(0., true);
    }

    /// <https://svgwg.org/specs/animations/#__svg__SVGAnimationElement__endElementAt>
    fn EndElementAt(&self, offset: Finite<f32>) {
        self.add_time((*offset).into(), true);
    }
}

impl VirtualMethods for SVGAnimationElement {
    fn super_type(&self) -> Option<&dyn VirtualMethods> {
        Some(self.upcast::<SVGElement>() as &dyn VirtualMethods)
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
        {
            let mut state = self.state.borrow_mut();
            state.timing = None;
            state.effect = None;
        }
        if self.upcast::<Node>().is_connected() {
            self.owner_document()
                .animation_manager()
                .drawings()
                .forget_events();
            self.wake();
        }
    }

    fn bind_to_tree(&self, cx: &mut JSContext, context: &BindContext) {
        if let Some(super_type) = self.super_type() {
            super_type.bind_to_tree(cx, context);
        }
        if context.tree_connected {
            self.rewind();
            self.owner_document()
                .animation_manager()
                .drawings()
                .add(self);
            self.wake();
        }
    }

    fn unbind_from_tree(&self, cx: &mut JSContext, context: &UnbindContext<'_>) {
        if let Some(super_type) = self.super_type() {
            super_type.unbind_from_tree(cx, context);
        }
        if context.tree_connected {
            self.owner_document()
                .animation_manager()
                .drawings()
                .remove(self);
            self.wake();
        }
    }
}
