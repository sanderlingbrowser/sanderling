//! Recordings of what the thread of a page does: what comes from the page's process is checked here
//! and brought into the shapes of Chrome's profiles and traces.
//!
//! `event_loop/recording.rs` in servo-script makes them, `performance.js` asks for them. All times
//! are microseconds since the start of the recording.

use std::collections::HashMap;
use std::ops::Range;

use serde::Deserialize;
use serde_json::{Value, json};

use super::{Answer, Done, Failure};

/// As in the page's process, whose word for it does not count.
const MOST_ENTRIES: usize = 200_000;
const MOST_TEXTS: usize = 20_000;
const MOST_NODES: usize = 100_000;
const MOST_SAMPLES: usize = 700_000;
const LONGEST_TEXT: usize = 2000;
/// Calls in the flame chart. Each sample can begin many new ones.
const MOST_CALLS: usize = 1_000_000;
/// A task of this length keeps the user waiting, as in Chrome.
pub const LONG_TASK: u32 = 50_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Task,
    Script,
    Timer,
    Event,
    Layout,
    Frame,
    Collection,
    Microtasks,
    Mark,
    Measure,
    Moment,
    Other,
}

impl Kind {
    /// In the order of the numbers in `event_loop/recording.rs`.
    const ALL: [Self; 12] = [
        Self::Task,
        Self::Script,
        Self::Timer,
        Self::Event,
        Self::Layout,
        Self::Frame,
        Self::Collection,
        Self::Microtasks,
        Self::Mark,
        Self::Measure,
        Self::Moment,
        Self::Other,
    ];

    /// Whether the thread is busy with it. The others are only notes about a time.
    pub fn is_work(self) -> bool {
        !matches!(self, Self::Mark | Self::Measure | Self::Moment)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Entry {
    pub kind: Kind,
    name: u32,
    detail: u32,
    pub start: u32,
    pub length: u32,
    /// How many others it is part of.
    pub depth: u16,
}

impl Entry {
    pub fn end(&self) -> u32 {
        self.start.saturating_add(self.length)
    }

    /// Whether it is not part of another, and so long that the user can notice.
    pub fn is_long(&self) -> bool {
        self.kind.is_work() && self.depth == 0 && self.length > LONG_TASK
    }
}

/// Where a function is. Lines and columns count from 1, and 0 is for what is not known.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct Function(pub String, pub String, pub u32, pub u32, pub u32);

impl Function {
    pub fn name(&self) -> &str {
        if self.0.is_empty() { "(anonymous)" } else { &self.0 }
    }

    /// Its address with line and column.
    pub fn place(&self) -> String {
        if self.3 == 0 { self.1.clone() } else { format!("{}:{}:{}", self.1, self.3, self.4) }
    }

    /// The end of its address with the line, for where there is little room.
    pub fn short_place(&self) -> String {
        let address = self.1.split(['?', '#']).next().unwrap_or_default();
        let file = address.trim_end_matches('/').rsplit('/').next().unwrap_or_default();
        if self.3 == 0 { file.to_owned() } else { format!("{file}:{}", self.3) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Node {
    pub function: u32,
    pub parent: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    pub at: u32,
    pub length: u32,
    pub node: u32,
    pub line: u32,
}

/// Which functions ran. The first node is the root, and each comes after its parent.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Profile {
    pub functions: Vec<Function>,
    pub nodes: Vec<Node>,
    pub samples: Vec<Sample>,
}

/// A function that ran for a while, as far as the samples can tell.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Call {
    pub start: u32,
    pub end: u32,
    pub node: u32,
    pub depth: u16,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Recording {
    /// Microseconds since 1970.
    pub started_at: u64,
    pub length: u32,
    /// How many entries from the beginning are missing.
    pub lost: u32,
    texts: Vec<String>,
    /// By their start, and what is part of another after it.
    pub entries: Vec<Entry>,
    pub profile: Profile,
}

#[derive(Deserialize)]
struct Written {
    #[serde(rename = "startedAt")]
    started_at: u64,
    length: u32,
    lost: u32,
    texts: Vec<String>,
    entries: Vec<u32>,
    profile: Option<WrittenProfile>,
}

#[derive(Deserialize)]
struct WrittenProfile {
    functions: Vec<Function>,
    nodes: Vec<u32>,
    samples: Vec<u32>,
}

fn shorten(text: &mut String) {
    text.truncate(text.floor_char_boundary(LONGEST_TEXT));
}

impl Recording {
    /// Reads what the page's process has written. That can be anything.
    pub fn parse(text: &str) -> Result<Self, String> {
        let written: Written = serde_json::from_str(text).map_err(|error| error.to_string())?;
        let too_much = || Err("The recording is too long".to_owned());
        let mut texts = written.texts;
        if texts.len() > MOST_TEXTS || written.entries.len() / 5 > MOST_ENTRIES {
            return too_much();
        }
        texts.iter_mut().for_each(shorten);
        let mut entries = Vec::with_capacity(written.entries.len() / 5);
        for entry in written.entries.as_chunks::<5>().0 {
            let [kind, name, detail, start, length] = *entry;
            let Some(kind) = Kind::ALL.get(kind as usize) else { continue };
            if start > written.length {
                continue;
            }
            let length = length.min(written.length - start);
            entries.push(Entry { kind: *kind, name, detail, start, length, depth: 0 });
        }
        // What ends first was written first, so of two with the same times the later is outside.
        entries.reverse();
        entries.sort_by_key(|entry| (entry.start, u32::MAX - entry.length));
        nest(&mut entries);
        let profile = match written.profile {
            Some(profile) => Profile::parse(profile)?,
            None => Profile::default(),
        };
        Ok(Self {
            // Far enough from the end of what a number in JSON can be.
            started_at: written.started_at.min(1 << 52),
            length: written.length,
            lost: written.lost,
            texts,
            entries,
            profile,
        })
    }

    pub fn name(&self, entry: &Entry) -> &str {
        self.texts.get(entry.name as usize).map_or("", String::as_str)
    }

    pub fn detail(&self, entry: &Entry) -> &str {
        self.texts.get(entry.detail as usize).map_or("", String::as_str)
    }

    pub fn long_tasks(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(|entry| entry.is_long())
    }

    /// How long the thread was busy with each kind, without the time of what is inside.
    pub fn own_times(&self) -> HashMap<Kind, u64> {
        let mut times: HashMap<Kind, i64> = HashMap::new();
        let mut outer: Vec<&Entry> = Vec::new();
        for entry in self.entries.iter().filter(|entry| entry.kind.is_work()) {
            outer.truncate(entry.depth.into());
            *times.entry(entry.kind).or_default() += i64::from(entry.length);
            if let Some(outer) = outer.last() {
                *times.entry(outer.kind).or_default() -= i64::from(entry.length);
            }
            outer.push(entry);
        }
        times.into_iter().map(|(kind, time)| (kind, time.max(0) as u64)).collect()
    }
}

/// Finds out what is part of what.
fn nest(entries: &mut [Entry]) {
    let mut ends: Vec<u32> = Vec::new();
    for entry in entries.iter_mut().filter(|entry| entry.kind.is_work()) {
        while ends.last().is_some_and(|end| *end <= entry.start) {
            ends.pop();
        }
        // Times are rounded, so that a part can seem to go on for a little longer.
        if let Some(end) = ends.last() {
            entry.length = entry.length.min(end - entry.start);
        }
        entry.depth = u16::try_from(ends.len()).unwrap_or(u16::MAX);
        ends.push(entry.end());
    }
}

impl Profile {
    fn parse(written: WrittenProfile) -> Result<Self, String> {
        let WrittenProfile { mut functions, nodes, samples } = written;
        if functions.len() > MOST_NODES
            || nodes.len() / 2 > MOST_NODES
            || samples.len() / 4 > MOST_SAMPLES
        {
            return Err("The profile is too long".into());
        }
        for function in &mut functions {
            shorten(&mut function.0);
            shorten(&mut function.1);
        }
        let nodes: Vec<Node> = (nodes.as_chunks::<2>().0.iter())
            .map(|&[function, parent]| Node { function, parent })
            .collect();
        let is_right = |(index, node): (usize, &Node)| {
            (node.parent as usize) < index && (node.function as usize) < functions.len()
        };
        if !nodes.iter().enumerate().skip(1).all(is_right) {
            return Err("The profile makes no sense".into());
        }
        let mut last = 0;
        let mut read = Vec::with_capacity(samples.len() / 4);
        for &[at, length, node, line] in samples.as_chunks::<4>().0 {
            if at < last || node as usize >= nodes.len() {
                return Err("The profile makes no sense".into());
            }
            // Of two samples that are close to each other, the second only has the time since the first.
            let length = length.min(at - last);
            read.push(Sample { at, length, node, line });
            last = at;
        }
        Ok(Self { functions, nodes, samples: read })
    }

    pub fn function(&self, node: u32) -> Option<&Function> {
        let node = self.nodes.get(node as usize).filter(|_| node > 0)?;
        self.functions.get(node.function as usize)
    }

    /// The nodes from the outermost function to this one.
    fn path(&self, mut node: u32, path: &mut Vec<u32>) {
        path.clear();
        while node > 0 {
            path.push(node);
            node = self.nodes[node as usize].parent;
        }
        path.reverse();
    }

    /// The calls for a flame chart: samples that follow each other count as one call of what they have
    /// in common. By their depth, and then by their start.
    pub fn calls(&self) -> Vec<Vec<Call>> {
        let mut levels: Vec<Vec<Call>> = Vec::new();
        let (mut before, mut path) = (Vec::new(), Vec::new());
        let (mut last, mut count) = (0, 0);
        for sample in &self.samples {
            let start = sample.at - sample.length;
            self.path(sample.node, &mut path);
            // Between them the thread did something else.
            let is_new = start > last;
            let same = match is_new {
                true => 0,
                false => before.iter().zip(&path).take_while(|(one, other)| one == other).count(),
            };
            for (depth, node) in path.iter().enumerate() {
                if levels.len() <= depth {
                    levels.push(Vec::new());
                }
                if depth < same && let Some(call) = levels[depth].last_mut() {
                    call.end = sample.at;
                } else if count < MOST_CALLS {
                    count += 1;
                    let depth16 = depth as u16;
                    levels[depth].push(Call { start, end: sample.at, node: *node, depth: depth16 });
                } else {
                    return levels;
                }
            }
            std::mem::swap(&mut before, &mut path);
            last = sample.at;
        }
        levels
    }

    /// Chrome's `Profiler.Profile`. Between the samples it has `(program)` during a task and
    /// `(idle)` otherwise.
    fn to_chrome(&self, recording: &Recording) -> Value {
        let ticks = self.ticks();
        let frame = |function: Option<&Function>, name: &str| match function {
            Some(function) => json!({
                "functionName": function.0,
                "scriptId": function.2.to_string(),
                "url": function.1,
                // These count from 0.
                "lineNumber": i64::from(function.3) - 1,
                "columnNumber": i64::from(function.4) - 1,
            }),
            None => json!({
                "functionName": name,
                "scriptId": "0",
                "url": "",
                "lineNumber": -1,
                "columnNumber": -1,
            }),
        };
        let (idle, program) = (self.nodes.len().max(1) as u32 + 1, self.nodes.len().max(1) as u32 + 2);
        let mut children: Vec<Vec<u32>> = vec![Vec::new(); self.nodes.len().max(1)];
        for (index, node) in self.nodes.iter().enumerate().skip(1) {
            children[node.parent as usize].push(index as u32 + 1);
        }
        children[0].extend([program, idle]);
        let steps = self.steps(recording, idle - 1, program - 1);
        let mut hits: HashMap<u32, u32> = HashMap::new();
        for (_, node) in &steps {
            *hits.entry(*node).or_default() += 1;
        }
        let hits = |node: u32| hits.get(&node).copied().unwrap_or_default();
        let mut nodes = Vec::with_capacity(children.len() + 2);
        for (index, children) in children.iter().enumerate() {
            let index = index as u32;
            let mut node = json!({
                "id": index + 1,
                "callFrame": frame(self.function(index), "(root)"),
                "hitCount": hits(index),
            });
            if !children.is_empty() {
                node["children"] = json!(children);
            }
            if let Some(ticks) = ticks.get(&index) {
                let ticks = ticks.iter().map(|(line, ticks)| json!({ "line": line, "ticks": ticks }));
                node["positionTicks"] = ticks.collect();
            }
            nodes.push(node);
        }
        for (id, name) in [(idle, "(idle)"), (program, "(program)")] {
            nodes.push(json!({ "id": id, "callFrame": frame(None, name), "hitCount": hits(id - 1) }));
        }
        let start = recording.started_at;
        json!({
            "nodes": nodes,
            "startTime": start,
            "endTime": start + u64::from(recording.length),
            "samples": steps.iter().map(|(_, node)| node + 1).collect::<Vec<_>>(),
            "timeDeltas": deltas(&steps),
        })
    }

    fn ticks(&self) -> HashMap<u32, Vec<(u32, u32)>> {
        let mut ticks: HashMap<u32, HashMap<u32, u32>> = HashMap::new();
        for sample in self.samples.iter().filter(|sample| sample.line > 0) {
            *ticks.entry(sample.node).or_default().entry(sample.line).or_default() += 1;
        }
        let sorted = |lines: HashMap<u32, u32>| {
            let mut lines: Vec<_> = lines.into_iter().collect();
            lines.sort_unstable();
            lines
        };
        ticks.into_iter().map(|(node, lines)| (node, sorted(lines))).collect()
    }

    /// Which node runs from which time on, until the next one. In Chrome's profiles a sample stands
    /// for the time after it, in ours for the time before.
    fn steps(&self, recording: &Recording, idle: u32, program: u32) -> Vec<(u32, u32)> {
        let tasks: Vec<&Entry> = (recording.entries.iter())
            .filter(|entry| entry.kind.is_work() && entry.depth == 0)
            .collect();
        let otherwise = |time: u32| {
            let next = tasks.partition_point(|task| task.end() <= time);
            let is_busy = tasks.get(next).is_some_and(|task| task.start <= time);
            if is_busy { program } else { idle }
        };
        let mut steps = vec![(0, idle)];
        for (index, sample) in self.samples.iter().enumerate() {
            steps.push((sample.at - sample.length, sample.node));
            let next = self.samples.get(index + 1);
            if next.is_none_or(|next| next.at - next.length > sample.at) {
                steps.push((sample.at, otherwise(sample.at)));
            }
        }
        steps
    }
}

fn deltas(steps: &[(u32, u32)]) -> Vec<u32> {
    let mut last = 0;
    let since_last = |&(time, _): &(u32, u32)| time - std::mem::replace(&mut last, time);
    steps.iter().map(since_last).collect()
}

/// Own and total times of nodes and functions, in microseconds.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Times {
    pub own: Vec<u64>,
    pub total: Vec<u64>,
    pub children: Vec<Vec<u32>>,
    pub function_own: Vec<u64>,
    /// A function that calls itself counts once.
    pub function_total: Vec<u64>,
    /// The nodes of each function.
    pub places: Vec<Vec<u32>>,
}

impl Times {
    /// `during`: only what ran then.
    pub fn new(profile: &Profile, during: Range<u32>) -> Self {
        let (nodes, functions) = (&profile.nodes, profile.functions.len());
        let mut own = vec![0; nodes.len()];
        for sample in &profile.samples {
            let start = (sample.at - sample.length).max(during.start);
            own[sample.node as usize] += u64::from(sample.at.min(during.end).saturating_sub(start));
        }
        let mut total = own.clone();
        let mut children = vec![Vec::new(); nodes.len()];
        for (index, node) in nodes.iter().enumerate().skip(1).rev() {
            total[node.parent as usize] += total[index];
            children[node.parent as usize].push(index as u32);
        }
        for children in &mut children {
            children.retain(|child| total[*child as usize] > 0);
            children.sort_by_key(|child| u64::MAX - total[*child as usize]);
        }
        let mut times = Self {
            function_own: vec![0; functions],
            function_total: vec![0; functions],
            places: vec![Vec::new(); functions],
            ..Self::default()
        };
        // How often each function is in the path that leads to the node at hand.
        let mut open = vec![0_u32; functions];
        let mut left: Vec<(u32, bool)> = Vec::new();
        left.extend(children.first().into_iter().flatten().map(|child| (*child, true)));
        while let Some((node, is_entered)) = left.pop() {
            let (function, node) = (nodes[node as usize].function as usize, node as usize);
            if !is_entered {
                open[function] -= 1;
                continue;
            }
            times.places[function].push(node as u32);
            times.function_own[function] += own[node];
            if open[function] == 0 {
                times.function_total[function] += total[node];
            }
            open[function] += 1;
            left.push((node as u32, false));
            left.extend(children[node].iter().map(|child| (*child, true)));
        }
        Self { own, total, children, ..times }
    }

    /// The functions that took the most time themselves come first.
    pub fn by_own_time(&self) -> Vec<u32> {
        let mut functions: Vec<u32> = (0..self.function_own.len() as u32)
            .filter(|function| self.function_total[*function as usize] > 0)
            .collect();
        functions.sort_by_key(|function| {
            let function = *function as usize;
            (u64::MAX - self.function_own[function], u64::MAX - self.function_total[function])
        });
        functions
    }

    /// Who called what ended up in these nodes, for a table from the bottom up: the caller, its nodes
    /// with the ones they stand for, and how much of the time was for it.
    pub fn callers(&self, profile: &Profile, places: &[(u32, u32)]) -> Vec<Caller> {
        let mut found: HashMap<u32, Caller> = HashMap::new();
        for &(node, origin) in places {
            let parent = profile.nodes[node as usize].parent;
            let own = self.own[origin as usize];
            if parent == 0 || own == 0 {
                continue;
            }
            let function = profile.nodes[parent as usize].function;
            let caller = found.entry(function).or_insert_with(|| Caller {
                function,
                time: 0,
                places: Vec::new(),
            });
            caller.time += own;
            caller.places.push((parent, origin));
        }
        let mut found: Vec<_> = found.into_values().collect();
        found.sort_by_key(|caller| (u64::MAX - caller.time, caller.function));
        found
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Caller {
    pub function: u32,
    pub time: u64,
    pub places: Vec<(u32, u32)>,
}

/// Brings what the page says into the shape that Chrome gives it. The recording of `Timeline.stop`
/// is one of ours: see [`Recording::parse`].
pub(super) fn shaped(method: &str, done: Done) -> Done {
    if method != "Profiler.stop" {
        return done;
    }
    Box::new(move |answer: Answer| {
        done(answer.and_then(|answer| {
            let recording = read(&answer).map_err(Failure::new)?;
            Ok(json!({ "profile": recording.profile.to_chrome(&recording) }))
        }));
    })
}

/// From the answer to `Timeline.stop`.
pub fn read(answer: &Value) -> Result<Recording, String> {
    let text = answer.get("recording").and_then(Value::as_str);
    Recording::parse(text.ok_or("The page has not said what it recorded")?)
}

const PROCESS: u32 = 1;
const THREAD: u32 = 1;
const FRAME: &str = "1";
const TIMELINE: &str = "devtools.timeline";

impl Recording {
    /// The recording as a trace that Chrome's developer tools open. `url` is the page's address.
    pub fn trace(&self, url: &str) -> String {
        let at = |time: u32| self.started_at + u64::from(time);
        let event = |ph: &str, name: &str, category: &str, time: u32, args: Value| {
            json!({
                "ph": ph, "name": name, "cat": category, "ts": at(time),
                "pid": PROCESS, "tid": THREAD, "args": args,
            })
        };
        let about = |name: &str, value: &str| {
            event("M", name, "__metadata", 0, json!({ "name": value }))
        };
        let frames = json!([{ "frame": FRAME, "url": url, "name": "", "processId": PROCESS,
            "isOutermostMainFrame": true, "isInPrimaryMainFrame": true }]);
        let mut events = vec![
            about("process_name", "Renderer"),
            about("thread_name", "CrRendererMain"),
            event("I", "TracingStartedInBrowser", "disabled-by-default-devtools.timeline", 0, json!({
                "data": { "frameTreeNodeId": 1, "persistentIds": true, "frames": frames },
            })),
            event("I", "navigationStart", "blink.user_timing", 0, json!({ "frame": FRAME, "data": {
                "documentLoaderURL": url, "isLoadingMainFrame": true, "isOutermostMainFrame": true,
                "navigationId": "1",
            }})),
        ];
        for (index, entry) in self.entries.iter().enumerate() {
            let (name, detail) = (self.name(entry), self.detail(entry));
            let span = |name: &str, category: &str, args: Value| {
                let mut event = event("X", name, category, entry.start, args);
                event["dur"] = entry.length.into();
                event
            };
            match entry.kind {
                Kind::Task => {
                    let mut task = "RunTask";
                    if entry.depth > 0 {
                        task = name;
                    }
                    let category = "disabled-by-default-devtools.timeline";
                    events.push(span(task, category, json!({ "kind": name })));
                }
                Kind::Script => {
                    let args = json!({ "data": { "url": detail, "frame": FRAME } });
                    events.push(span("EvaluateScript", TIMELINE, args));
                }
                Kind::Timer => {
                    events.push(span("TimerFire", TIMELINE, json!({ "data": { "frame": FRAME } })));
                }
                Kind::Event => {
                    let args = json!({ "data": { "type": name } });
                    events.push(span("EventDispatch", TIMELINE, args));
                }
                Kind::Layout => {
                    let args = json!({ "beginData": { "frame": FRAME }, "endData": {} });
                    events.push(span("Layout", TIMELINE, args));
                }
                Kind::Frame if name.contains("callback") => {
                    let args = json!({ "data": { "id": index, "frame": FRAME } });
                    events.push(span("FireAnimationFrame", TIMELINE, args));
                }
                Kind::Frame => events.push(span("PrePaint", TIMELINE, json!({ "kind": name }))),
                Kind::Collection => {
                    events.push(span("MajorGC", "devtools.timeline,v8", json!({ "kind": detail })));
                }
                Kind::Microtasks => events.push(span("RunMicrotasks", TIMELINE, json!({}))),
                Kind::Other => events.push(span(name, TIMELINE, json!({}))),
                Kind::Mark => {
                    let args = json!({ "data": { "startTime": f64::from(entry.start) / 1e3 } });
                    events.push(event("I", name, "blink.user_timing", entry.start, args));
                }
                Kind::Measure => {
                    for (ph, time) in [("b", entry.start), ("e", entry.end())] {
                        let mut event = event(ph, name, "blink.user_timing", time, json!({}));
                        event["id"] = format!("{index:#x}").into();
                        events.push(event);
                    }
                }
                Kind::Moment => {
                    let (name, category) = match name {
                        "load" => ("MarkLoad", TIMELINE),
                        "DOMContentLoaded" => ("MarkDOMContent", TIMELINE),
                        "first paint" => ("firstPaint", "loading,rail,devtools.timeline"),
                        "first contentful paint" => {
                            ("firstContentfulPaint", "loading,rail,devtools.timeline")
                        }
                        name => (name, TIMELINE),
                    };
                    let args = json!({ "frame": FRAME, "data": {
                        "frame": FRAME, "isMainFrame": true, "isOutermostMainFrame": true,
                        "navigationId": "1", "page": FRAME,
                    }});
                    events.push(event("I", name, category, entry.start, args));
                }
            }
            // Of an instant event Chrome wants to know what it is about.
            if let Some(last) = events.last_mut().filter(|last| last["ph"] == "I") {
                last["s"] = "t".into();
            }
        }
        if !self.profile.samples.is_empty() {
            let mut profile = self.profile.to_chrome(self);
            let mut parents = HashMap::new();
            for node in profile["nodes"].as_array().into_iter().flatten() {
                for child in node["children"].as_array().into_iter().flatten() {
                    parents.insert(child.as_u64(), node["id"].clone());
                }
            }
            let nodes: Vec<Value> = (profile["nodes"].as_array().into_iter().flatten())
                .map(|node| {
                    let mut short = json!({ "id": node["id"], "callFrame": node["callFrame"] });
                    if let Some(parent) = parents.get(&node["id"].as_u64()) {
                        short["parent"] = parent.clone();
                    }
                    short
                })
                .collect();
            let category = "disabled-by-default-v8.cpu_profiler";
            let start = json!({ "data": { "startTime": self.started_at } });
            let chunk = json!({ "data": {
                "cpuProfile": { "nodes": nodes, "samples": profile["samples"].take() },
                "timeDeltas": profile["timeDeltas"].take(),
            }});
            for (name, time, args) in [("Profile", 0, start), ("ProfileChunk", self.length, chunk)] {
                let mut event = event("P", name, category, time, args);
                event["id"] = "0x1".into();
                events.push(event);
            }
        }
        json!({ "traceEvents": events, "metadata": { "source": "Sanderling" } }).to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 0: a task of 60 ms with a script in it, which has a layout. 80 ms: a mark.
    fn example() -> Recording {
        let text = json!({
            "startedAt": 1_000_000, "length": 100_000, "lost": 0,
            "texts": ["", "ScriptEvent", "script", "https://a.example/a.js", "layout", "here"],
            "entries": [
                4, 4, 0, 20_000, 10_000,
                1, 2, 3, 5_000, 50_000,
                0, 1, 0, 0, 60_000,
                8, 5, 0, 80_000, 0,
            ],
            "profile": {
                "functions": [["outer", "https://a.example/a.js", 7, 1, 1], ["", "", 7, 3, 9]],
                // outer, outer > anonymous, outer > anonymous > outer
                "nodes": [0, 0, 0, 0, 1, 1, 0, 2],
                "samples": [
                    10_000, 1_000, 1, 2,
                    11_000, 1_200, 2, 4,
                    12_000, 1_000, 3, 2,
                    50_000, 1_000, 1, 0,
                ],
            },
        });
        Recording::parse(&text.to_string()).unwrap()
    }

    #[test]
    fn entries_know_what_they_are_part_of() {
        let recording = example();
        let seen: Vec<_> = (recording.entries.iter())
            .map(|entry| (recording.name(entry), entry.start, entry.depth))
            .collect();
        assert_eq!(
            seen,
            [("ScriptEvent", 0, 0), ("script", 5_000, 1), ("layout", 20_000, 2), ("here", 80_000, 0)]
        );
        assert_eq!(recording.long_tasks().count(), 1);
        let own = recording.own_times();
        assert_eq!(own[&Kind::Task], 10_000);
        assert_eq!(own[&Kind::Script], 40_000);
        assert_eq!(own[&Kind::Layout], 10_000);
        assert!(!own.contains_key(&Kind::Mark));
    }

    #[test]
    fn times_add_up() {
        let recording = example();
        let times = Times::new(&recording.profile, 0..u32::MAX);
        assert_eq!(times.own, [0, 2_000, 1_000, 1_000]);
        assert_eq!(times.total, [4_000, 4_000, 2_000, 1_000]);
        // `outer` is there twice, but its time counts once.
        assert_eq!(times.function_own, [3_000, 1_000]);
        assert_eq!(times.function_total, [4_000, 2_000]);
        assert_eq!(times.by_own_time(), [0, 1]);
        let callers = times.callers(&recording.profile, &[(1, 1), (3, 3)]);
        assert_eq!(callers, [Caller { function: 1, time: 1_000, places: vec![(2, 3)] }]);
        let part = Times::new(&recording.profile, 10_500..11_500);
        assert_eq!(part.total[1], 1_000);
        assert_eq!(part.own, [0, 0, 500, 500]);
    }

    #[test]
    fn samples_that_follow_each_other_are_one_call() {
        let calls = example().profile.calls();
        let spans = |level: usize| -> Vec<_> {
            calls[level].iter().map(|call| (call.start, call.end, call.node)).collect()
        };
        assert_eq!(calls.len(), 3);
        assert_eq!(spans(0), [(9_000, 12_000, 1), (49_000, 50_000, 1)]);
        assert_eq!(spans(1), [(10_000, 12_000, 2)]);
        assert_eq!(spans(2), [(11_000, 12_000, 3)]);
    }

    #[test]
    fn profiles_have_the_shape_of_chrome() {
        let recording = example();
        let profile = recording.profile.to_chrome(&recording);
        let nodes = profile["nodes"].as_array().unwrap();
        assert_eq!(nodes.len(), 6);
        assert_eq!(nodes[0]["callFrame"]["functionName"], "(root)");
        assert_eq!(nodes[0]["children"], json!([2, 6, 5]));
        assert_eq!(nodes[1]["callFrame"]["lineNumber"], 0);
        assert_eq!(nodes[1]["positionTicks"], json!([{ "line": 2, "ticks": 1 }]));
        // Idle, outer, anonymous, outer, the rest of the task, outer, and the rest of that.
        assert_eq!(profile["samples"], json!([5, 2, 3, 4, 6, 2, 6]));
        assert_eq!(
            profile["timeDeltas"],
            json!([0, 9_000, 1_000, 1_000, 1_000, 37_000, 1_000])
        );
        assert_eq!(profile["endTime"], 1_100_000);
    }

    #[test]
    fn traces_name_their_events_as_chrome_does() {
        let trace: Value = serde_json::from_str(&example().trace("https://a.example/")).unwrap();
        let events = trace["traceEvents"].as_array().unwrap();
        let find = |name: &str| events.iter().find(|event| event["name"] == name).unwrap();
        assert_eq!(find("RunTask")["dur"], 60_000);
        assert_eq!(find("EvaluateScript")["args"]["data"]["url"], "https://a.example/a.js");
        assert_eq!(find("here")["ts"], 1_080_000);
        let chunk = &find("ProfileChunk")["args"]["data"];
        assert_eq!(chunk["cpuProfile"]["nodes"][2]["parent"], 2);
        assert_eq!(
            chunk["cpuProfile"]["samples"].as_array().unwrap().len(),
            chunk["timeDeltas"].as_array().unwrap().len()
        );
    }

    #[test]
    fn nonsense_from_a_page_is_refused() {
        let with = |change: &dyn Fn(&mut Value)| {
            let mut text = json!({
                "startedAt": u64::MAX, "length": 10, "lost": 0, "texts": [],
                "entries": [0, 99, 99, 5, u32::MAX, 77, 0, 0, 0, 0, 0, 0, 0, 11, 1, 3],
                "profile": { "functions": [["f", "", 0, 0, 0]], "nodes": [9, 9, 0, 0], "samples": [] },
            });
            change(&mut text);
            Recording::parse(&text.to_string())
        };
        let recording = with(&|_| {}).unwrap();
        assert_eq!(recording.entries.len(), 1);
        assert_eq!(recording.entries[0].end(), 10);
        assert_eq!(recording.name(&recording.entries[0]), "");
        recording.trace("");
        assert!(with(&|text| text["profile"]["nodes"] = json!([0, 0, 0, 1])).is_err());
        assert!(with(&|text| text["profile"]["nodes"] = json!([0, 0, 5, 0])).is_err());
        assert!(with(&|text| text["profile"]["samples"] = json!([1, 1, 2, 0])).is_err());
        assert!(with(&|text| text["profile"]["samples"] = json!([5, 1, 1, 0, 4, 1, 1, 0])).is_err());
        assert!(with(&|text| text["entries"] = json!(vec![0; 5 * MOST_ENTRIES + 5])).is_err());
        assert!(Recording::parse("{}").is_err());
    }
}
