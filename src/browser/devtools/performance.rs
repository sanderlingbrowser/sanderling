//! Records what the thread of a page does, and shows it: frames, tasks and what is in them, the
//! functions that ran, and which of them took the time.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;
use std::sync::{Arc, mpsc};

use serde_json::{Value, json};
use servo::WebViewId;
use vello_cpu::kurbo::{Point, Rect};
use winit::event::KeyEvent;
use winit::keyboard::{Key, NamedKey};

use super::ui::{
    BAR, BG, BLUE, CHOSEN, Context, GOLD, HOVER, Hits, INK, MINT, MUTED, Paint, RED, ROW, RULE,
    SMALL, Scroll, Split, TEXT, TOOLBAR, Tool, VIOLET, button, toolbar,
};
use crate::canvas::Color;
use crate::files;
use crate::inspect::performance::{Call, Entry, Kind, LONG_TASK, Recording, Times, read};

/// The height of a bar in the tracks.
const BAR_HEIGHT: f64 = 16.;
const OVERVIEW: f64 = 44.;
const RULER: f64 = 18.;
/// How finely the overview is worked out.
const COLUMNS: usize = 1000;
/// The shortest time that the tracks can show, in microseconds.
const SHORTEST: f64 = 20.;
/// Marks and measures that overlap are put below each other, up to this.
const MOST_NOTES: usize = 4;
const GREEN: Color = Color::from_rgb8(142, 214, 137);
const GREY: Color = Color::from_rgb8(108, 121, 138);

/// Something in a track, from one time to another.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Bar {
    start: u32,
    end: u32,
    /// Its place in what the track is about.
    item: u32,
}

/// Bars beside each other, by their start.
type Lane = Vec<Bar>;

/// What is to be drawn of a lane, in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Piece {
    start: f64,
    end: f64,
    item: u32,
    /// Whether it stands for more than one bar.
    is_merged: bool,
}

/// The part of the time that shows, in microseconds.
#[derive(Clone, Copy, Debug, PartialEq)]
struct View {
    start: f64,
    end: f64,
}

impl View {
    fn length(&self) -> f64 {
        self.end - self.start
    }

    fn time_at(&self, x: f64, area: Rect) -> f64 {
        self.start + (x - area.x0) / area.width().max(1.) * self.length()
    }

    fn x_of(&self, time: f64, area: Rect) -> f64 {
        area.x0 + (time - self.start) / self.length() * area.width()
    }

    /// Stays within the recording.
    fn at(start: f64, length: f64, most: f64) -> Self {
        let most = most.max(SHORTEST);
        let length = length.clamp(SHORTEST, most);
        let start = start.clamp(0., most - length);
        Self { start, end: start + length }
    }

    /// Makes what shows `factor` times as long; what is at `time` stays there.
    fn zoom(&self, time: f64, factor: f64, most: f64) -> Self {
        let length = (self.length() * factor).clamp(SHORTEST, most.max(SHORTEST));
        let part = (time - self.start) / self.length();
        Self::at(time - part * length, length, most)
    }
}

/// Finds what shows of a lane. This takes about as many steps as there are pixels, however many bars
/// there are: those that are narrower than one are drawn as one with their neighbours.
fn visible(lane: &[Bar], view: View, area: Rect) -> Vec<Piece> {
    let mut pieces: Vec<Piece> = Vec::new();
    let mut next = lane.partition_point(|bar| f64::from(bar.end) < view.start);
    while let Some(bar) = lane.get(next).filter(|bar| f64::from(bar.start) <= view.end) {
        let start = view.x_of(bar.start.into(), area).max(area.x0);
        let end = view.x_of(bar.end.into(), area).min(area.x1);
        if end - start >= 1. {
            pieces.push(Piece { start, end, item: bar.item, is_merged: false });
            next += 1;
            continue;
        }
        let pixel = start.floor() + 1.;
        let after = view.time_at(pixel, area);
        let rest = &lane[next + 1..];
        let count = rest.partition_point(|other| f64::from(other.end) < after);
        let piece = Piece { start: pixel - 1., end: pixel, item: bar.item, is_merged: count > 0 };
        match pieces.last_mut() {
            Some(last) if last.is_merged && last.end >= piece.start => last.end = pixel,
            _ => pieces.push(piece),
        }
        next += 1 + count;
    }
    pieces
}

/// Puts bars that overlap into different lanes. What finds no room is left out.
fn spread(bars: impl Iterator<Item = Bar>, most: usize) -> Vec<Lane> {
    let mut lanes: Vec<Lane> = Vec::new();
    for bar in bars {
        let is_free = |lane: &Lane| lane.last().is_none_or(|last| last.end < bar.start);
        match lanes.iter_mut().position(|lane| is_free(lane)) {
            Some(place) => lanes[place].push(bar),
            None if lanes.len() < most => lanes.push(vec![bar]),
            None => {}
        }
    }
    lanes
}

/// For each column, how much of its time each group took, from 0 to 1.
fn overview(recording: &Recording) -> Vec<[f32; GROUPS]> {
    let mut columns = vec![[0.; GROUPS]; COLUMNS];
    let column = f64::from(recording.length.max(1)) / COLUMNS as f64;
    // Until when each group goes on, as what is inside something of the same group is not more.
    let mut until = [0; GROUPS];
    for entry in recording.entries.iter().filter(|entry| entry.kind.is_work()) {
        let groups = if entry.depth == 0 { [Some(0), group(entry.kind)] } else { [None, group(entry.kind)] };
        for group in groups.into_iter().flatten() {
            let start = entry.start.max(until[group]);
            if start >= entry.end() {
                continue;
            }
            until[group] = entry.end();
            let (start, end) = (f64::from(start) / column, f64::from(entry.end()) / column);
            for index in start as usize..(end.ceil() as usize).min(COLUMNS) {
                let part = end.min(index as f64 + 1.) - start.max(index as f64);
                columns[index][group] += part as f32;
            }
        }
    }
    columns
}

/// Everything, scripts, layout, frames and garbage collections.
const GROUPS: usize = 5;
const GROUP_COLORS: [Color; GROUPS] = [GREY, GOLD, VIOLET, GREEN, RED];

fn group(kind: Kind) -> Option<usize> {
    match kind {
        Kind::Script | Kind::Timer | Kind::Event | Kind::Microtasks => Some(1),
        Kind::Layout => Some(2),
        Kind::Frame => Some(3),
        Kind::Collection => Some(4),
        _ => None,
    }
}

fn color(kind: Kind) -> Color {
    match kind {
        Kind::Mark | Kind::Measure => MINT,
        Kind::Moment => BLUE,
        kind => GROUP_COLORS[group(kind).unwrap_or_default()],
    }
}

/// Always the same one for the functions of a file.
fn function_color(address: &str) -> Color {
    const COLORS: [Color; 6] = [
        GOLD,
        BLUE,
        GREEN,
        Color::from_rgb8(240, 173, 142),
        Color::from_rgb8(148, 211, 218),
        Color::from_rgb8(214, 190, 235),
    ];
    let hash = address.bytes().fold(0_u32, |hash, byte| hash.wrapping_mul(31) ^ u32::from(byte));
    COLORS[hash as usize % COLORS.len()]
}

/// A time in microseconds for people.
fn time(micros: f64) -> String {
    match micros {
        micros if micros < 1e3 => format!("{micros:.0} µs"),
        micros if micros < 1e4 => format!("{:.2} ms", micros / 1e3),
        micros if micros < 1e6 => format!("{:.1} ms", micros / 1e3),
        micros => format!("{:.2} s", micros / 1e6),
    }
}

/// How far apart the lines of the ruler are, so that there are at most so many.
fn step(length: f64, most: f64) -> f64 {
    let least = length / most.max(1.);
    let power = 10_f64.powf(least.max(1.).log10().floor());
    let steps = [1., 2., 5., 10.].map(|part| part * power);
    steps.into_iter().find(|step| *step >= least).unwrap_or(steps[3])
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Page {
    #[default]
    BottomUp,
    TopDown,
    Details,
    Metrics,
}

/// A line of one of the tables.
struct Line {
    function: u32,
    own: u64,
    total: u64,
    depth: usize,
    has_more: bool,
    is_open: bool,
    /// The functions or nodes that lead to it.
    path: Vec<u32>,
}

/// What was recorded, and what of it is worked out once.
struct Shown {
    recording: Arc<Recording>,
    frames: Vec<Lane>,
    notes: Vec<Lane>,
    work: Vec<Lane>,
    /// By their depth.
    calls: Vec<Vec<Call>>,
    call_lanes: Vec<Lane>,
    overview: Vec<[f32; GROUPS]>,
    own_times: Vec<(Kind, u64)>,
    times: Times,
    /// For which part of the time `times` are.
    times_during: Range<u32>,
}

impl Shown {
    fn new(recording: Recording) -> Self {
        let bar = |(item, entry): (usize, &Entry)| Bar {
            start: entry.start,
            end: entry.end(),
            item: item as u32,
        };
        let entries = &recording.entries;
        let all = || entries.iter().enumerate();
        let is_frame = |entry: &Entry| recording.name(entry) == "update of the rendering";
        let frames = all().filter(|(_, entry)| is_frame(entry)).map(bar).collect();
        let notes = spread(all().filter(|(_, entry)| !entry.kind.is_work()).map(bar), MOST_NOTES);
        let mut work: Vec<Lane> = Vec::new();
        for (item, entry) in all().filter(|(_, entry)| entry.kind.is_work()) {
            let depth = usize::from(entry.depth);
            if work.len() <= depth {
                work.resize_with(depth + 1, Vec::new);
            }
            work[depth].push(bar((item, entry)));
        }
        let calls = recording.profile.calls();
        let lane = |calls: &Vec<Call>| {
            let bar = |(item, call): (usize, &Call)| Bar {
                start: call.start,
                end: call.end,
                item: item as u32,
            };
            calls.iter().enumerate().map(bar).collect()
        };
        let mut own_times: Vec<_> = recording.own_times().into_iter().collect();
        own_times.sort_by_key(|(_, time)| u64::MAX - time);
        let times_during = 0..recording.length;
        Self {
            frames: vec![frames],
            notes,
            work,
            call_lanes: calls.iter().map(lane).collect(),
            calls,
            overview: overview(&recording),
            own_times,
            times: Times::new(&recording.profile, times_during.clone()),
            times_during,
            recording: Arc::new(recording),
        }
    }

    fn view(&self) -> View {
        View::at(0., self.recording.length.into(), self.recording.length.into())
    }

    /// Works the times out again if they are for another part.
    fn look_at(&mut self, during: Range<u32>) -> bool {
        let is_new = during != self.times_during;
        if is_new {
            self.times = Times::new(&self.recording.profile, during.clone());
            self.times_during = during;
        }
        is_new
    }

    fn lines(&self, page: Page, open: &[Vec<u32>]) -> Vec<Line> {
        let mut lines = Vec::new();
        let profile = &self.recording.profile;
        if page == Page::TopDown {
            let first = self.times.children.first().cloned().unwrap_or_default();
            self.top_down(&first, &mut Vec::new(), open, &mut lines);
            return lines;
        }
        for function in self.times.by_own_time() {
            let index = function as usize;
            // What only calls others comes last, and there is nothing to say about its callers.
            let own = self.times.function_own[index];
            let places: Vec<_> = self.times.places[index].iter().map(|it| (*it, *it)).collect();
            let path = vec![function];
            let callers = match own {
                0 => Vec::new(),
                _ if open.contains(&path) => self.times.callers(profile, &places),
                _ => Vec::new(),
            };
            lines.push(Line {
                function,
                own,
                total: self.times.function_total[index],
                depth: 0,
                has_more: own > 0 && places.iter().any(|(node, _)| profile.nodes[*node as usize].parent > 0),
                is_open: open.contains(&path),
                path: path.clone(),
            });
            self.bottom_up(callers, path, open, &mut lines);
        }
        lines
    }

    fn bottom_up(
        &self,
        callers: Vec<crate::inspect::performance::Caller>,
        path: Vec<u32>,
        open: &[Vec<u32>],
        lines: &mut Vec<Line>,
    ) {
        for caller in callers {
            let mut path = path.clone();
            path.push(caller.function);
            let next = self.times.callers(&self.recording.profile, &caller.places);
            let is_open = open.contains(&path);
            lines.push(Line {
                function: caller.function,
                own: caller.time,
                total: caller.time,
                depth: path.len() - 1,
                has_more: !next.is_empty(),
                is_open,
                path: path.clone(),
            });
            if is_open {
                self.bottom_up(next, path, open, lines);
            }
        }
    }

    fn top_down(&self, nodes: &[u32], path: &mut Vec<u32>, open: &[Vec<u32>], lines: &mut Vec<Line>) {
        for &node in nodes {
            path.push(node);
            let children = &self.times.children[node as usize];
            let is_open = open.contains(path);
            lines.push(Line {
                function: self.recording.profile.nodes[node as usize].function,
                own: self.times.own[node as usize],
                total: self.times.total[node as usize],
                depth: path.len() - 1,
                has_more: !children.is_empty(),
                is_open,
                path: path.clone(),
            });
            if is_open {
                self.top_down(children, path, open, lines);
            }
            path.pop();
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum State {
    #[default]
    Resting,
    Recording,
    /// Recording, and the page is on its way.
    Reloading,
    /// The page collects what it has.
    Stopping,
}

/// What the page has answered since the last drawing.
#[derive(Default)]
struct Inbox {
    started: Option<Result<(), String>>,
    recording: Option<Result<Recording, String>>,
    metrics: Option<Value>,
    /// What became of the file, or nothing if none was chosen.
    saved: Option<Option<Result<(), String>>>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Chosen {
    Entry(u32),
    Call { depth: u16, item: u32 },
}

#[derive(Clone, Debug, PartialEq)]
enum Hit {
    Record,
    Reload,
    Save,
    Clear,
    Page(Page),
    Overview,
    Tracks,
    Bar(Chosen),
    Line(usize),
    Arrow(usize),
    /// What a long task is, in the details.
    Go(u32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Held {
    /// The tracks, where they were pressed and how they were, and whether they have moved.
    Tracks { from: Point, view: View, scroll: f64, has_moved: bool },
    Overview,
}

#[derive(Default)]
pub(super) struct Performance {
    tab: Option<WebViewId>,
    url: String,
    state: State,
    inbox: Rc<RefCell<Inbox>>,
    note: Option<String>,
    saving: RefCell<Option<mpsc::Receiver<Result<(), String>>>>,
    shown: Option<Shown>,
    view: Option<View>,
    chosen: Option<Chosen>,
    metrics: Vec<(String, f64)>,
    page: Page,
    open: Vec<Vec<u32>>,
    lines: Vec<Line>,
    chosen_line: Option<usize>,
    table: Scroll,
    tracks: Scroll,
    split: Option<Split>,
    hits: Hits<Hit>,
    pointed: Option<Hit>,
    held: Option<Held>,
    overview_area: Rect,
    tracks_area: Rect,
    table_area: Rect,
    is_dirty: bool,
}

impl Performance {
    fn start(&mut self, ctx: &Context, reloads: bool) {
        let Some(page) = ctx.page.cloned() else { return };
        self.note = None;
        self.url = page.url().map_or(String::new(), |url| url.to_string());
        self.state = if reloads { State::Reloading } else { State::Recording };
        let inbox = self.inbox.clone();
        ctx.ask("Timeline.start", json!({ "anew": true }), move |answer| {
            if reloads && answer.is_ok() {
                page.reload();
            }
            let started = answer.map(drop).map_err(|failure| failure.message);
            inbox.borrow_mut().started = Some(started);
        });
    }

    fn stop(&mut self, ctx: &Context, after_load: bool) {
        if !after_load {
            self.state = State::Stopping;
        }
        let inbox = self.inbox.clone();
        ctx.ask("Timeline.stop", json!({ "afterLoad": after_load }), move |answer| {
            let recording = match answer {
                Ok(answer) => read(&answer),
                // The user did not wait for the page.
                Err(_) if after_load => return,
                Err(failure) => Err(failure.message),
            };
            inbox.borrow_mut().recording = Some(recording);
        });
        self.ask_for_metrics(ctx);
    }

    fn ask_for_metrics(&self, ctx: &Context) {
        let inbox = self.inbox.clone();
        ctx.ask("Performance.getMetrics", json!({}), move |answer| {
            inbox.borrow_mut().metrics = answer.ok();
        });
    }

    fn save(&mut self, ctx: &Context) {
        let Some(shown) = &self.shown else { return };
        let (recording, url) = (shown.recording.clone(), self.url.clone());
        let (send, saved) = mpsc::channel();
        files::save_as(ctx.window, None, "recording.json", "json", move |path| {
            if let Some(path) = path {
                let written = std::fs::write(path, recording.trace(&url));
                let _ = send.send(written.map_err(|error| error.to_string()));
            }
        });
        self.saving.replace(Some(saved));
    }

    /// Takes in what has arrived since the last drawing.
    fn read_inbox(&mut self) {
        let Inbox { started, recording, metrics, saved } = self.inbox.take();
        if let Some(Err(message)) = started {
            self.state = State::Resting;
            self.note = Some(message);
        }
        match recording {
            Some(Ok(recording)) => {
                self.state = State::Resting;
                self.show(recording);
            }
            Some(Err(message)) => {
                self.state = State::Resting;
                self.note = Some(message);
            }
            None => {}
        }
        if let Some(metrics) = metrics {
            let metrics = metrics.get("metrics").and_then(Value::as_array).cloned();
            self.metrics = (metrics.unwrap_or_default().iter())
                .take(50)
                .filter_map(|it| Some((it["name"].as_str()?.to_owned(), it["value"].as_f64()?)))
                .collect();
        }
        if let Some(saved) = saved {
            self.note = saved.map(|saved| match saved {
                Ok(()) => "Recording saved".into(),
                Err(error) => error,
            });
        }
    }

    /// Puts what became of the file into the inbox.
    fn poll_saving(&self) {
        let mut saving = self.saving.borrow_mut();
        let saved = match saving.as_ref().map(mpsc::Receiver::try_recv) {
            None | Some(Err(mpsc::TryRecvError::Empty)) => return,
            Some(result) => result.ok(),
        };
        *saving = None;
        self.inbox.borrow_mut().saved = Some(saved);
    }

    fn show(&mut self, recording: Recording) {
        self.note = match recording.lost {
            0 if recording.profile.samples.is_empty() => Some("No script was seen running".into()),
            0 => None,
            lost => Some(format!("The first {lost} steps are missing")),
        };
        let shown = Shown::new(recording);
        self.view = Some(shown.view());
        self.shown = Some(shown);
        self.chosen = None;
        self.open.clear();
        (self.table, self.tracks) = Default::default();
        self.look_again();
    }

    /// Makes the lines of the table anew.
    fn look_again(&mut self) {
        self.chosen_line = None;
        self.lines = match &self.shown {
            Some(shown) if matches!(self.page, Page::BottomUp | Page::TopDown) => {
                shown.lines(self.page, &self.open)
            }
            _ => Vec::new(),
        };
    }

    /// The tables are about what shows. While the user drags it they stay as they are.
    fn settle(&mut self) {
        let (Some(shown), Some(view)) = (&mut self.shown, self.view) else { return };
        if shown.look_at(view.start.floor() as u32..view.end.ceil() as u32) {
            self.look_again();
        }
    }

    fn move_to(&mut self, view: View) {
        self.is_dirty |= self.view != Some(view);
        self.view = Some(view);
    }

    fn length(&self) -> f64 {
        self.shown.as_ref().map_or(0., |shown| shown.recording.length.into())
    }

    /// The times of what was chosen.
    fn times_of(&self, chosen: Chosen) -> Option<(u32, u32)> {
        let shown = self.shown.as_ref()?;
        match chosen {
            Chosen::Entry(item) => {
                let entry = shown.recording.entries.get(item as usize)?;
                Some((entry.start, entry.end()))
            }
            Chosen::Call { depth, item } => {
                let call = shown.calls.get(usize::from(depth))?.get(item as usize)?;
                Some((call.start, call.end))
            }
        }
    }

    fn go_to(&mut self, chosen: Chosen) {
        self.chosen = Some(chosen);
        if let Some((start, end)) = self.times_of(chosen) {
            let length = f64::from(end - start).max(SHORTEST);
            self.move_to(View::at(f64::from(start) - length * 0.1, length * 1.2, self.length()));
        }
        self.is_dirty = true;
    }

    // Drawing

    fn draw_bar(&mut self, g: &mut Paint, bar: Rect) {
        let has_recording = self.shown.is_some();
        let mut items = match self.state {
            State::Resting => {
                vec![("Record", Hit::Record, RED), ("Reload and record", Hit::Reload, INK)]
            }
            State::Recording | State::Reloading => vec![("Stop", Hit::Record, RED)],
            State::Stopping => Vec::new(),
        };
        if has_recording && self.state == State::Resting {
            items.extend([("Save", Hit::Save, INK), ("Clear", Hit::Clear, INK)]);
        }
        let mut x = bar.x0;
        for (text, hit, ink) in items {
            let place = button(g, text, x, bar, ink);
            if place.x1 > bar.x1 {
                break;
            }
            if self.pointed.as_ref() == Some(&hit) {
                g.fill(place.inset((0., -3.)), HOVER);
                button(g, text, x, bar, ink);
            }
            self.hits.add(place, hit);
            x = place.x1;
        }
        let note = match self.state {
            State::Recording => Some("Recording…"),
            State::Reloading => Some("Recording while the page loads…"),
            State::Stopping => Some("Reading the recording…"),
            State::Resting => self.note.as_deref(),
        };
        if let Some(note) = note {
            g.cell(note, Rect::new(x + 8., bar.y0, bar.x1 - 6., bar.y1), 12., MUTED);
        }
    }

    fn draw_overview(&mut self, g: &mut Paint, area: Rect) {
        let (Some(shown), Some(view)) = (&self.shown, self.view) else { return };
        self.overview_area = area;
        self.hits.add(area, Hit::Overview);
        g.fill(area, BAR);
        let columns = (area.width() as usize).max(1);
        let floor = area.y1 - 1.;
        for x in 0..columns {
            let from = x * COLUMNS / columns;
            let to = ((x + 1) * COLUMNS / columns).max(from + 1).min(COLUMNS);
            for (group, color) in GROUP_COLORS.into_iter().enumerate() {
                let part = &shown.overview[from..to];
                let most = part.iter().map(|it| it[group]).fold(0., f32::max).min(1.);
                let height = f64::from(most) * (area.height() - 8.);
                if height >= 0.5 {
                    g.block(area.x0 + x as f64, floor - height, 1., height, color);
                }
            }
        }
        let whole = shown.view();
        let mut last = f64::MIN;
        for task in shown.recording.long_tasks() {
            let start = whole.x_of(task.start.into(), area);
            let end = whole.x_of(task.end().into(), area).max(start + 2.);
            // There can be many, but not many that are apart.
            if end > last + 1. {
                g.block(start, area.y0, end - start, 4., RED);
                last = end;
            }
        }
        if view != whole {
            let (start, end) = (whole.x_of(view.start, area), whole.x_of(view.end, area));
            let shade = BG.with_alpha(0.65);
            g.fill(Rect { x1: start, ..area }, shade);
            g.fill(Rect { x0: end, ..area }, shade);
            for x in [start, end] {
                g.block(x.min(area.x1 - 1.), area.y0, 1., area.height(), INK);
            }
        }
        g.block(area.x0, area.y1 - 1., area.width(), 1., RULE);
    }

    fn draw_ruler(&self, g: &mut Paint, area: Rect, lines_to: f64) {
        let Some(view) = self.view else { return };
        let step = step(view.length(), area.width() / 80.);
        let mut at = (view.start / step).ceil() * step;
        while at <= view.end {
            let x = view.x_of(at, area).round();
            g.block(x, area.y0, 1., lines_to - area.y0, RULE);
            let place = Rect::new(x + 4., area.y0, (x + 78.).min(area.x1), area.y1);
            g.cell(&time(at), place, SMALL, MUTED);
            at += step;
        }
    }

    fn draw_tracks(&mut self, g: &mut Paint, area: Rect) {
        let (Some(shown), Some(view)) = (&self.shown, self.view) else { return };
        let recording = &shown.recording;
        let ruler = Rect { y1: area.y0 + RULER, ..area };
        let area = Rect { y0: ruler.y1, ..area };
        self.tracks_area = area;
        self.hits.add(area, Hit::Tracks);
        let tracks: [(&str, &[Lane]); 4] = [
            ("Frames", &shown.frames),
            ("Marks", &shown.notes),
            ("Main thread", &shown.work),
            ("JavaScript", &shown.call_lanes),
        ];
        let height = |lanes: &[Lane]| match lanes.len() {
            0 => 0.,
            count => 16. + count as f64 * BAR_HEIGHT + 6.,
        };
        let all = tracks.iter().map(|(_, lanes)| height(lanes)).sum();
        self.tracks.fit(all, area.height());
        self.draw_ruler(g, ruler, area.y1);
        let (hits, chosen, pointed) = (&mut self.hits, self.chosen, &self.pointed);
        let scroll = self.tracks;
        g.within(area, |g| {
            let mut y = area.y0 - scroll.offset;
            for (track, (title, lanes)) in tracks.into_iter().enumerate() {
                if lanes.is_empty() {
                    continue;
                }
                g.cell(title, Rect::new(area.x0 + 6., y, area.x1, y + 16.), SMALL, MUTED);
                for (depth, lane) in lanes.iter().enumerate() {
                    let top = y + 16. + depth as f64 * BAR_HEIGHT;
                    if top + BAR_HEIGHT < area.y0 || top > area.y1 {
                        continue;
                    }
                    for piece in visible(lane, view, area) {
                        let (hit, text, color, is_long) = if track == 3 {
                            let call = &shown.calls[depth][piece.item as usize];
                            let function = recording.profile.function(call.node);
                            let hit = Chosen::Call { depth: depth as u16, item: piece.item };
                            let name = function.map_or("", |function| function.name());
                            let color = function_color(function.map_or("", |it| &it.1));
                            (hit, name, color, false)
                        } else {
                            let entry = &recording.entries[piece.item as usize];
                            let name = recording.name(entry);
                            (Chosen::Entry(piece.item), name, color(entry.kind), entry.is_long())
                        };
                        let bar = Rect::new(piece.start, top, piece.end, top + BAR_HEIGHT - 1.);
                        if piece.is_merged {
                            g.fill(bar, color.with_alpha(0.6));
                            continue;
                        }
                        // What has no length is still to be seen, and to be hit.
                        let width = (bar.width() - 0.5).max(1.);
                        g.block(bar.x0, bar.y0, width, bar.height(), color);
                        let is_chosen = chosen == Some(hit);
                        if is_chosen || *pointed == Some(Hit::Bar(hit)) {
                            let line = if is_chosen { INK } else { MUTED };
                            g.block(bar.x0, bar.y1 - 2., width, 2., line);
                            g.block(bar.x0, bar.y0, width, 1., line);
                        }
                        if is_long {
                            g.block(bar.x0, bar.y0, width, 3., RED);
                        }
                        if width > 24. {
                            let place = Rect::new(bar.x0 + 4., bar.y0, bar.x1 - 3., bar.y1);
                            g.cell(text, place, SMALL, BG);
                        } else if track == 1 && lane.len() < 200 {
                            // Marks have no room of their own.
                            let place = Rect::new(bar.x0 + 4., bar.y0, bar.x0 + 110., bar.y1);
                            g.cell(text, place, SMALL, color);
                        }
                        let target = bar.inset(((3. - width).max(0.), 0.)).intersect(area);
                        hits.add(target, Hit::Bar(hit));
                    }
                }
                y += height(lanes);
            }
        });
        g.scrollbar(area, &self.tracks);
    }

    fn draw_table(&mut self, g: &mut Paint, area: Rect) {
        let Some(shown) = &self.shown else { return };
        let head = Rect { y1: area.y0 + ROW, ..area };
        let body = Rect { y0: head.y1, ..area };
        // The names get what the times leave.
        let wide = if area.width() < 420. { 62. } else { 110. };
        let columns = |row: Rect| {
            let own = Rect { x0: row.x0 + 8., x1: row.x0 + wide, ..row };
            let total = Rect { x0: own.x1 + 6., x1: own.x1 + wide, ..row };
            (own, total, Rect { x0: total.x1 + 4., x1: row.x1 - 8., ..row })
        };
        let (own, total, name) = columns(head);
        for (place, text) in [(own, "Own time"), (total, "Total time"), (name, "Function")] {
            g.cell(text, place, SMALL, MUTED);
        }
        self.table.fit(self.lines.len() as f64 * ROW, body.height());
        self.table_area = body;
        let during = f64::from(shown.times.total.first().map_or(0, |time| *time as u32)).max(1.);
        let (hits, lines, table) = (&mut self.hits, &self.lines, self.table);
        let (chosen, pointed) = (self.chosen_line, &self.pointed);
        let functions = &shown.recording.profile.functions;
        g.within(body, |g| {
            for index in table.rows(ROW, lines.len()) {
                let y = body.y0 + index as f64 * ROW - table.offset;
                let row = Rect::new(body.x0, y, body.x1, y + ROW);
                if chosen == Some(index) {
                    g.fill(row, CHOSEN);
                } else if matches!(pointed, Some(Hit::Line(it) | Hit::Arrow(it)) if *it == index) {
                    g.fill(row, HOVER);
                }
                let line = &lines[index];
                let (own, total, name) = columns(row);
                for (place, micros) in [(own, line.own), (total, line.total)] {
                    let part = micros as f64 / during;
                    g.fill(Rect { x1: place.x0 + (place.width() - 8.) * part.min(1.), ..place }.inset((3., -2.)), RULE);
                    let text = match wide > 100. {
                        true => format!("{}  {:.1} %", time(micros as f64), part * 100.),
                        false => time(micros as f64),
                    };
                    g.cell(&text, place, SMALL, if micros == 0 { MUTED } else { INK });
                }
                hits.add(row.intersect(body), Hit::Line(index));
                // Deep calls must not leave the table.
                let x = name.x0 + (line.depth.min(40) as f64 * 11.).min(name.width() * 0.5);
                if line.has_more {
                    g.arrow(Point::new(x + 6., row.center().y), line.is_open, MUTED);
                    let place = Rect::new(x - 2., row.y0, x + 14., row.y1);
                    hits.add(place.intersect(body), Hit::Arrow(index));
                }
                let Some(function) = functions.get(line.function as usize) else { continue };
                let room = Rect { x0: x + 16., ..name };
                let end = g.cell(function.name(), room, TEXT, INK);
                let place = Rect { x0: end + 12., ..room };
                g.cell(&function.short_place(), place, SMALL, MUTED);
            }
        });
        if self.lines.is_empty() {
            let text = "No script ran in this part of the time";
            g.cell(text, Rect::new(body.x0 + 8., body.y0, body.x1, body.y0 + ROW), 12., MUTED);
        }
        g.scrollbar(body, &self.table);
    }

    /// What there is to say about what was chosen, or else about the long tasks.
    fn details(&self) -> Vec<(String, String, Option<u32>)> {
        let Some(shown) = &self.shown else { return Vec::new() };
        let recording = &shown.recording;
        let line = |name: &str, value: String| (name.to_owned(), value, None);
        let times = |start: u32, end: u32| {
            [
                line("Start", time(start.into())),
                line("Length", time((end - start).into())),
            ]
        };
        match self.chosen {
            Some(Chosen::Entry(item)) => {
                let Some(entry) = recording.entries.get(item as usize) else { return Vec::new() };
                let mut lines = vec![line("Name", recording.name(entry).into())];
                lines.push(line("Kind", format!("{:?}", entry.kind)));
                lines.extend(times(entry.start, entry.end()));
                if !recording.detail(entry).is_empty() {
                    lines.push(line("About", recording.detail(entry).into()));
                }
                if entry.is_long() {
                    let text = format!("more than {}: input waits", time(LONG_TASK.into()));
                    lines.push(line("Long task", text));
                }
                lines
            }
            Some(Chosen::Call { depth, item }) => {
                let call = shown.calls.get(usize::from(depth)).and_then(|it| it.get(item as usize));
                let Some(call) = call else { return Vec::new() };
                let Some(function) = recording.profile.function(call.node) else {
                    return Vec::new();
                };
                let mut lines = vec![line("Function", function.name().into())];
                lines.push(line("Place", function.place()));
                lines.extend(times(call.start, call.end));
                let node = call.node as usize;
                lines.push(line("All such calls", time(shown.times.total[node] as f64)));
                lines.push(line("Without callees", time(shown.times.own[node] as f64)));
                lines
            }
            None => {
                let long = (recording.entries.iter().enumerate())
                    .filter(|(_, entry)| entry.is_long())
                    .take(1000);
                let mut lines: Vec<_> = long
                    .map(|(item, entry)| {
                        let text = format!(
                            "{} at {}",
                            time(entry.length.into()),
                            time(entry.start.into())
                        );
                        (recording.name(entry).to_owned(), text, Some(item as u32))
                    })
                    .collect();
                if lines.is_empty() {
                    lines.push(line("Long tasks", "none".into()));
                }
                lines
            }
        }
    }

    fn metric_lines(&self) -> Vec<(String, String, Option<u32>)> {
        let mut lines = Vec::new();
        if let Some(shown) = &self.shown {
            let recording = &shown.recording;
            for (kind, own) in &shown.own_times {
                lines.push((format!("{kind:?}"), time(*own as f64), None));
            }
            let long: Vec<_> = recording.long_tasks().collect();
            // As Chrome's total blocking time: what is more than 50 ms.
            let blocked: u64 = long.iter().map(|task| u64::from(task.length - LONG_TASK)).sum();
            lines.push(("Long tasks".into(), long.len().to_string(), None));
            lines.push(("Blocked by them".into(), time(blocked as f64), None));
            for entry in recording.entries.iter().filter(|entry| entry.kind == Kind::Moment).take(100) {
                lines.push((recording.name(entry).into(), time(entry.start.into()), None));
            }
        }
        for (name, value) in &self.metrics {
            let text = match name.as_str() {
                "JSHeapUsedSize" => format!("{:.1} MB", value / 1e6),
                "Documents" | "Frames" | "Nodes" => format!("{value:.0}"),
                _ if *value > 0. => time(value * 1e6),
                _ => "–".into(),
            };
            lines.push((name.clone(), text, None));
        }
        lines
    }

    fn draw_pairs(&mut self, g: &mut Paint, area: Rect, pairs: &[(String, String, Option<u32>)]) {
        self.table.fit(pairs.len() as f64 * ROW, area.height());
        self.table_area = area;
        let wide = (area.width() * 0.4).min(190.);
        g.within(area, |g| {
            for index in self.table.rows(ROW, pairs.len()) {
                let (name, value, goes) = &pairs[index];
                let y = area.y0 + index as f64 * ROW - self.table.offset;
                let row = Rect::new(area.x0, y, area.x1, y + ROW);
                if let Some(item) = goes {
                    if self.pointed == Some(Hit::Go(*item)) {
                        g.fill(row, HOVER);
                    }
                    self.hits.add(row.intersect(area), Hit::Go(*item));
                }
                g.cell(name, Rect { x0: row.x0 + 8., x1: row.x0 + wide, ..row }, 12., MUTED);
                g.cell(value, Rect { x0: row.x0 + wide + 8., x1: row.x1 - 8., ..row }, 12., INK);
            }
        });
        g.scrollbar(area, &self.table);
    }

    fn draw_pages(&mut self, g: &mut Paint, area: Rect) {
        let bar = Rect { y1: area.y0 + TOOLBAR - 4., ..area };
        g.fill(bar, BAR);
        let mut x = bar.x0;
        for (text, page) in [
            ("Bottom-up", Page::BottomUp),
            ("Top-down", Page::TopDown),
            ("Details", Page::Details),
            ("Metrics", Page::Metrics),
        ] {
            let is_shown = self.page == page;
            let place = button(g, text, x, bar, if is_shown { INK } else { MUTED });
            if is_shown {
                g.block(place.x0 + 6., bar.y1 - 2., place.width() - 12., 2., MINT);
            }
            self.hits.add(place, Hit::Page(page));
            x = place.x1;
        }
        let area = Rect { y0: bar.y1, ..area };
        match self.page {
            Page::BottomUp | Page::TopDown => self.draw_table(g, area),
            Page::Details => {
                let details = self.details();
                self.draw_pairs(g, area, &details);
            }
            Page::Metrics => {
                let metrics = self.metric_lines();
                self.draw_pairs(g, area, &metrics);
            }
        }
    }
}

impl Tool for Performance {
    fn draw(&mut self, g: &mut Paint, area: Rect) {
        self.poll_saving();
        self.read_inbox();
        if self.held.is_none() {
            self.settle();
        }
        self.is_dirty = false;
        self.hits.clear();
        g.fill(area, BG);
        let (bar, rest) = toolbar(g, area);
        self.draw_bar(g, bar);
        if self.shown.is_none() {
            for (index, text) in [
                "Record, use the page, then stop.",
                "Reload and record shows how the page loads.",
            ]
            .into_iter()
            .enumerate()
            {
                let y = rest.y0 + 12. + index as f64 * 20.;
                g.cell(text, Rect::new(rest.x0 + 12., y, rest.x1 - 8., y + 20.), TEXT, MUTED);
            }
            return;
        }
        let overview = Rect { y1: (rest.y0 + OVERVIEW).min(rest.y1), ..rest };
        self.draw_overview(g, overview);
        let rest = Rect { y0: overview.y1, ..rest };
        // One above the other also where it is wide: time needs the room.
        let split = self.split.get_or_insert_with(|| Split::new(0.55));
        let line = (rest.y0 + rest.height() * split.at).round();
        self.draw_tracks(g, Rect { y1: line, ..rest });
        g.block(rest.x0, line, rest.width(), 1., RULE);
        self.draw_pages(g, Rect { y0: line + 1., ..rest });
    }

    fn is_dirty(&self) -> bool {
        self.poll_saving();
        let inbox = self.inbox.borrow();
        let has_answer = inbox.started.is_some() || inbox.recording.is_some();
        self.is_dirty || has_answer || inbox.metrics.is_some() || inbox.saved.is_some()
    }

    fn page_changed(&mut self, ctx: &Context) {
        let tab = ctx.page.map(servo::WebView::id);
        // The page of a tab may change while it is recorded. That is what is to be seen then.
        if self.tab != tab {
            let split = self.split.take();
            *self = Self { tab, split, ..Self::default() };
        }
        self.is_dirty = true;
    }

    fn event(&mut self, event: &crate::inspect::Event, ctx: &Context) {
        if event.method == "DOM.documentUpdated" && self.state == State::Reloading {
            self.state = State::Recording;
            self.stop(ctx, true);
            self.is_dirty = true;
        }
    }

    fn press(&mut self, point: Point, ctx: &Context) {
        self.is_dirty = true;
        match self.hits.at(point) {
            None => {}
            Some(Hit::Record) => match self.state {
                State::Resting => self.start(ctx, false),
                State::Recording | State::Reloading => self.stop(ctx, false),
                State::Stopping => {}
            },
            Some(Hit::Reload) => self.start(ctx, true),
            Some(Hit::Save) => self.save(ctx),
            Some(Hit::Clear) => {
                (self.shown, self.view, self.chosen, self.note) = (None, None, None, None);
                self.look_again();
            }
            Some(Hit::Page(page)) => {
                self.page = page;
                self.open.clear();
                self.table = Scroll::default();
                self.look_again();
                if page == Page::Metrics {
                    self.ask_for_metrics(ctx);
                }
            }
            Some(Hit::Overview) => {
                self.held = Some(Held::Overview);
                self.point(Some(point), ctx);
            }
            Some(Hit::Bar(chosen)) if ctx.clicks >= 2 => self.go_to(chosen),
            Some(Hit::Tracks | Hit::Bar(_)) => {
                if let Some(view) = self.view {
                    let scroll = self.tracks.offset;
                    self.held = Some(Held::Tracks { from: point, view, scroll, has_moved: false });
                }
            }
            Some(Hit::Line(index)) => self.chosen_line = Some(index),
            Some(Hit::Arrow(index)) => {
                if let Some(line) = self.lines.get(index) {
                    match self.open.iter().position(|path| *path == line.path) {
                        Some(place) => drop(self.open.swap_remove(place)),
                        None => self.open.push(line.path.clone()),
                    }
                    self.look_again();
                    self.chosen_line = Some(index);
                }
            }
            Some(Hit::Go(item)) => self.go_to(Chosen::Entry(item)),
        }
    }

    fn point(&mut self, point: Option<Point>, _: &Context) {
        let Some(point) = point else {
            self.is_dirty |= self.pointed.take().is_some();
            return;
        };
        match self.held {
            Some(Held::Overview) => {
                let (Some(view), length) = (self.view, self.length()) else { return };
                let whole = View::at(0., length, length);
                let middle = whole.time_at(point.x, self.overview_area);
                self.move_to(View::at(middle - view.length() / 2., view.length(), length));
            }
            Some(Held::Tracks { from, view, scroll, has_moved }) => {
                let by = point - from;
                if !has_moved && by.hypot() < 4. {
                    return;
                }
                self.held = Some(Held::Tracks { from, view, scroll, has_moved: true });
                let start = view.start - by.x / self.tracks_area.width().max(1.) * view.length();
                self.move_to(View::at(start, view.length(), self.length()));
                self.tracks.offset = (scroll - by.y).clamp(0., self.tracks.most());
                self.is_dirty = true;
            }
            None => {
                let pointed = self.hits.at(point);
                if self.pointed != pointed {
                    self.pointed = pointed;
                    self.is_dirty = true;
                }
            }
        }
    }

    fn release(&mut self, _: &Context) {
        if let Some(Held::Tracks { from, has_moved: false, .. }) = self.held {
            self.chosen = match self.hits.at(from) {
                Some(Hit::Bar(chosen)) => Some(chosen),
                _ => None,
            };
            if self.chosen.is_some() {
                self.page = Page::Details;
                self.table = Scroll::default();
            }
            self.is_dirty = true;
        }
        // The tables are out of date.
        self.is_dirty |= self.held.take().is_some();
    }

    fn scroll(&mut self, point: Point, by: (f64, f64), ctx: &Context) {
        if self.table_area.contains(point) {
            self.is_dirty |= self.table.by(by.1);
            return;
        }
        let area = match (self.tracks_area.contains(point), self.overview_area.contains(point)) {
            (true, _) => self.tracks_area,
            (_, true) => self.overview_area,
            _ => return,
        };
        let (Some(view), length) = (self.view, self.length()) else { return };
        let (x, y) = if ctx.modifiers.shift_key() { (by.0 + by.1, 0.) } else { by };
        let mut moved = view;
        if x != 0. {
            let start = view.start - x / area.width().max(1.) * view.length();
            moved = View::at(start, view.length(), length);
        }
        if y != 0. {
            let all = View::at(0., length, length);
            let shown = if area == self.overview_area { all } else { view };
            let time = shown.time_at(point.x, area).clamp(view.start, view.end);
            moved = moved.zoom(time, (-y / 300.).clamp(-2., 2.).exp(), length);
        }
        self.move_to(moved);
    }

    fn key(&mut self, event: &KeyEvent, ctx: &Context) -> bool {
        let (Some(view), length) = (self.view, self.length()) else { return false };
        if ctx.modifiers.control_key() || ctx.modifiers.alt_key() || ctx.modifiers.super_key() {
            return false;
        }
        let middle = (view.start + view.end) / 2.;
        let by = view.length() * 0.2;
        let moved = match &event.logical_key {
            Key::Named(NamedKey::ArrowLeft) => View::at(view.start - by, view.length(), length),
            Key::Named(NamedKey::ArrowRight) => View::at(view.start + by, view.length(), length),
            // As in Chrome.
            Key::Character(key) => match key.as_str() {
                "a" => View::at(view.start - by, view.length(), length),
                "d" => View::at(view.start + by, view.length(), length),
                "w" | "+" => view.zoom(middle, 0.7, length),
                "s" | "-" => view.zoom(middle, 1.4, length),
                "0" => View::at(0., length, length),
                _ => return false,
            },
            _ => return false,
        };
        self.move_to(moved);
        true
    }

    fn status(&self) -> Option<String> {
        let shown = self.shown.as_ref()?;
        let long = shown.recording.long_tasks().count();
        let view = self.view?;
        let tasks = if long == 1 { "task" } else { "tasks" };
        Some(format!("{} shown, {long} long {tasks}", time(view.length())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = Rect::new(0., 0., 100., 20.);

    fn lane(bars: &[(u32, u32)]) -> Lane {
        let bar = |(item, &(start, end)): (usize, &(u32, u32))| Bar { start, end, item: item as u32 };
        bars.iter().enumerate().map(bar).collect()
    }

    #[test]
    fn only_what_shows_is_drawn() {
        let lane = lane(&[(0, 100), (200, 400), (400, 450), (900, 1000)]);
        let view = View { start: 300., end: 800. };
        let pieces = visible(&lane, view, AREA);
        let items: Vec<_> = pieces.iter().map(|piece| (piece.item, piece.start, piece.end)).collect();
        assert_eq!(items, [(1, 0., 20.), (2, 20., 30.)]);
    }

    #[test]
    fn narrow_bars_are_merged() {
        // 200,000 bars of a microsecond with one between them.
        let bars: Vec<_> = (0..200_000).map(|index| (index * 2, index * 2 + 1)).collect();
        let view = View { start: 0., end: 400_000. };
        let pieces = visible(&lane(&bars), view, AREA);
        assert_eq!(pieces.len(), 1);
        assert!(pieces[0].is_merged);
        assert_eq!((pieces[0].start, pieces[0].end), (0., 100.));
        // Those that are apart stay apart.
        let pieces = visible(&lane(&[(0, 1), (5_000, 5_001), (5_002, 5_003)]), View { start: 0., end: 10_000. }, AREA);
        assert_eq!(pieces.len(), 2);
        assert!(!pieces[0].is_merged && pieces[1].is_merged);
    }

    #[test]
    fn zooming_keeps_what_is_pointed_at() {
        let view = View::at(0., 1000., 1000.);
        let near = view.zoom(250., 0.5, 1000.);
        assert_eq!(near, View { start: 125., end: 625. });
        assert_eq!(near.x_of(250., AREA), view.x_of(250., AREA));
        // Neither beyond the ends nor closer than makes sense.
        assert_eq!(near.zoom(250., 100., 1000.), view);
        assert_eq!(near.zoom(250., 1e-9, 1000.).length(), SHORTEST);
        assert_eq!(View::at(900., 500., 1000.), View { start: 500., end: 1000. });
        assert_eq!(View::at(0., 0., 0.).length(), SHORTEST);
    }

    #[test]
    fn notes_that_overlap_are_below_each_other() {
        let bars = lane(&[(0, 10), (5, 20), (6, 7), (11, 12)]);
        let lanes = spread(bars.into_iter(), 2);
        let items: Vec<Vec<u32>> =
            lanes.iter().map(|lane| lane.iter().map(|bar| bar.item).collect()).collect();
        assert_eq!(items, [vec![0, 3], vec![1]]);
    }

    #[test]
    fn times_are_written_for_people() {
        assert_eq!(time(12.), "12 µs");
        assert_eq!(time(1_234.), "1.23 ms");
        assert_eq!(time(56_789.), "56.8 ms");
        assert_eq!(time(2_500_000.), "2.50 s");
        assert_eq!(step(1000., 10.), 100.);
        assert_eq!(step(1100., 10.), 200.);
        assert_eq!(step(5., 100.), 1.);
    }

    #[test]
    fn tables_open_line_by_line() {
        // `outer` calls `inner`, which takes most of the time.
        let text = json!({
            "startedAt": 0, "length": 10_000, "lost": 0, "texts": [""], "entries": [0, 0, 0, 0, 10_000],
            "profile": {
                "functions": [["outer", "", 0, 0, 0], ["inner", "", 0, 0, 0]],
                "nodes": [0, 0, 0, 0, 1, 1],
                "samples": [1_000, 1_000, 1, 0, 9_000, 8_000, 2, 0],
            },
        });
        let shown = Shown::new(Recording::parse(&text.to_string()).unwrap());
        let seen = |page, open: &[Vec<u32>]| -> Vec<_> {
            let lines = shown.lines(page, open);
            lines.iter().map(|it| (it.function, it.own, it.total, it.depth, it.has_more)).collect()
        };
        assert_eq!(seen(Page::BottomUp, &[]), [(1, 8_000, 8_000, 0, true), (0, 1_000, 9_000, 0, false)]);
        assert_eq!(seen(Page::BottomUp, &[vec![1]])[1], (0, 8_000, 8_000, 1, false));
        assert_eq!(seen(Page::TopDown, &[]), [(0, 1_000, 9_000, 0, true)]);
        assert_eq!(seen(Page::TopDown, &[vec![1]])[1], (1, 8_000, 8_000, 1, false));
        // The thread was busy all the time.
        assert!(shown.overview.iter().all(|column| (column[0] - 1.).abs() < 0.01));
    }
}
