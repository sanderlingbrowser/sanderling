//! Drawing and hit testing use the same logical coordinates.
use super::ui::{BAR, BG, BLUE, GOLD, INK, MINT, MUTED, Paint, RED, ROW, RULE};
use super::{Browser, Filter, Front, Kind, MouseButton, Panel, chat, overlay};
use crate::canvas::Color;
use crate::parts::{Kind as PartKind, Part};
use crate::strip::{Colors, draw_field, draw_lines, field_position, scaled};
use vello_cpu::kurbo::{Point, Rect};

const TOP: f64 = 117.;
const FOOT: f64 = 74.;

fn field(w: f64, h: f64) -> Rect {
    Rect::new(30., h - 65., (w - 55.).max(32.), h - 31.)
}

impl Panel {
    fn paint(&mut self, width: u32, height: u32, s: f64, host: &str) {
        let chat = self.front == Front::Chat;
        let pane = if chat { &self.dialog } else { &self.console };
        let mut log = pane.log.0.borrow_mut();
        let is_tool = matches!(self.front, Front::Tool(_));
        let is_changed = match self.front_tool() {
            Some(tool) => tool.is_dirty(),
            None => log.dirty,
        };
        if !self.dirty && !is_changed && self.geometry == (width, height, s) {
            return;
        }
        self.geometry = (width, height, s);
        self.dirty = false;
        log.dirty &= is_tool;
        let w = width as f64 / s;
        let h = height as f64 / s;
        self.canvas.begin(width, height);
        let mut g = Paint {
            canvas: &mut self.canvas,
            fonts: &mut self.fonts,
            scale: s,
            is_focused: self.focused,
        };
        g.block(0., 0., w, h, BG);
        let rest = Self::draw_head(&mut g, &mut self.head_hits, self.front, w);
        if Self::draw_tool(&mut self.tools, self.front, &mut g, w, h, host) {
            if self.shows_more {
                Self::draw_more(&mut g, &mut self.head_hits, &rest, w, self.hover);
            }
            g.block(0., 0., 1., h, RULE);
            return g.canvas.finish();
        }
        if chat {
            let ready = self.chat.attachment.is_some();
            g.label(
                if ready {
                    "- Detach result"
                } else {
                    "+ Attach result"
                },
                16.,
                63.,
                13.,
                if ready {
                    MINT
                } else if self.console.log.0.borrow().result.is_some() {
                    INK
                } else {
                    MUTED
                },
            );
            if self.chat.pending.is_some() {
                g.label("Stop", w - 52., 63., 13., RED);
            } else if self.chat.proposal.is_some() {
                g.label("Review command >", w - 143., 63., 13., MINT);
            } else {
                g.label("Clear", w - 52., 63., 13., MUTED);
            }
        } else {
            let picker = &[
                &[(-6., 0.), (-6., -6.), (5., -6.), (5., -2.)][..],
                &[(-6., 3.), (-6., 6.), (-2., 6.)],
                &[(-1., -1.), (6., 2.), (3., 3.), (2., 6.), (-1., -1.)],
            ];
            let overflow = &[
                &[(-6., -6.), (-6., 6.)][..],
                &[(3., -6.), (3., 6.)],
                &[(-3., 0.), (7., 0.)],
                &[(5., -2.), (7., 0.), (5., 2.)],
            ];
            let camera = &[
                &[
                    (-7., -4.),
                    (-3., -4.),
                    (-2., -6.),
                    (2., -6.),
                    (3., -4.),
                    (7., -4.),
                    (7., 5.),
                    (-7., 5.),
                    (-7., -4.),
                ][..],
                &[(-2., -1.), (2., -1.), (2., 2.), (-2., 2.), (-2., -1.)],
            ];
            for (x, name, icon) in [
                (17., "Inspect", picker.as_slice()),
                (104., "Overflow", overflow.as_slice()),
                (198., "Shot", camera.as_slice()),
            ] {
                draw_lines(g.canvas, Point::new(x, 58.), icon, s, INK);
                g.label(name, x + 14., 63., 13., INK);
            }
            if w > 346. {
                g.label(
                    "Copy result",
                    w - 99.,
                    63.,
                    13.,
                    if log.result.is_some() { INK } else { MUTED },
                );
            }
            g.block(1., 76., w - 1., 31., BAR);
            for (x, label, filter, tint) in [
                (14., "All", Filter::All, MINT),
                (78., "Warn", Filter::Warnings, GOLD),
                (151., "Error", Filter::Errors, RED),
            ] {
                let count = log
                    .entries
                    .iter()
                    .filter(|(kind, _)| filter.includes(*kind))
                    .count();
                let selected = log.filter == filter;
                if selected {
                    g.block(x, 105., 48., 2., tint);
                }
                g.label(
                    &format!("{label} {count}"),
                    x,
                    96.,
                    12.,
                    if selected || count > 0 { tint } else { MUTED },
                );
            }
            g.label("Clear", w - 109., 96., 12., MUTED);
            g.label(
                if log.paused { "Resume" } else { "Pause" },
                w - 59.,
                96.,
                12.,
                if log.paused { GOLD } else { INK },
            );
        }
        g.block(0., 75., w, 1., RULE);
        let top = if chat { 85. } else { TOP };
        log.visible.clear();
        let available = (h - top - FOOT).max(0.);
        let rows = (available / ROW) as usize;
        let columns = ((w - 53.) / 7.9).max(1.) as usize;
        g.canvas
            .clip(scaled(Rect::new(1., 76., w, (h - FOOT).max(76.)), s));
        if log.entries.is_empty() {
            if chat {
                let (port, model) = chat::settings();
                g.label("LOCAL CHAT", 16., 111., 12., MINT);
                g.label(
                    &format!("127.0.0.1:{port}  /  {model}"),
                    16.,
                    138.,
                    14.,
                    INK,
                );
                for (i, line) in [
                    "Ask about a layout or a script.",
                    "Review each command before it runs.",
                    "Attach a result to share it with chat.",
                ]
                .iter()
                .enumerate()
                {
                    g.label(line, 16., 176. + i as f64 * ROW, 13., MUTED);
                }
            } else {
                g.label("QUICK START", 16., 142., 12., MUTED);
                for (i, (command, note)) in EXAMPLES.iter().enumerate() {
                    let y = 175. + i as f64 * 34.;
                    g.label(command, 16., y, 13., BLUE);
                    if w > 340. {
                        g.label(note, 187., y, 12., MUTED);
                    }
                    g.block(16., y + 12., w - 32., 1., RULE);
                }
            }
        } else {
            // Work backwards so a long transcript only shapes visible lines.
            let mut visible = Vec::new();
            let mut count = 0;
            for (kind, text) in log.entries.iter().rev() {
                if !log.filter.includes(*kind) {
                    continue;
                }
                let mut wrapped = Vec::new();
                for line in text.split('\n') {
                    let mut start = 0;
                    for (index, (byte, _)) in line.char_indices().enumerate() {
                        if index > 0 && index % columns == 0 {
                            wrapped.push(&line[start..byte]);
                            start = byte;
                        }
                    }
                    wrapped.push(&line[start..]);
                }
                for (i, line) in wrapped.into_iter().enumerate().rev() {
                    if count >= log.offset && visible.len() < rows {
                        visible.push((*kind, i == 0, line, text.clone()));
                    }
                    count += 1;
                }
            }
            let max = count.saturating_sub(rows);
            if log.offset > max {
                log.offset = max;
                log.dirty = true;
                drop(log);
                g.canvas.unclip();
                return self.paint(width, height, s, host);
            }
            if count == 0 {
                g.label("No matching messages", 16., top + 19., 13., MUTED);
            }
            let mut targets = Vec::new();
            for (i, (kind, first, line, entry)) in visible.into_iter().rev().enumerate() {
                targets.push(entry);
                let y = top + i as f64 * ROW;
                let (mark, color) = match kind {
                    Kind::Input => (">", MINT),
                    Kind::Output => ("=", BLUE),
                    Kind::Error => ("!", RED),
                    Kind::Page => ("|", MUTED),
                    Kind::Warning => ("!", GOLD),
                    Kind::PageError => ("!", RED),
                    Kind::Report => ("=", MINT),
                    Kind::Hint => ("#", GOLD),
                };
                if matches!(kind, Kind::Warning | Kind::Error | Kind::PageError) {
                    g.block(
                        1.,
                        y,
                        w - 1.,
                        ROW,
                        if matches!(kind, Kind::Warning) {
                            Color::from_rgb8(41, 34, 24)
                        } else {
                            Color::from_rgb8(45, 26, 33)
                        },
                    );
                    g.block(1., y, 2., ROW, color);
                }
                if matches!(kind, Kind::Input) {
                    g.block(1., y, w - 1., ROW, BAR);
                }
                if first {
                    g.label(mark, 14., y + 14., 14., color);
                }
                if first
                    && matches!(kind, Kind::Warning | Kind::PageError | Kind::Page)
                    && let Some((stamp, rest)) = line.split_once("  ")
                    && let Some((level, body)) = rest.split_once("  ")
                {
                    g.label(stamp, 31., y + 14., 11., MUTED);
                    g.label(level, 94., y + 14., 12., color);
                    g.label(body, 141., y + 14., 13., INK);
                    continue;
                }
                if matches!(kind, Kind::Report)
                    && !first
                    && let Some((name, value)) = line.split_once("  ")
                {
                    let value = value.trim_start();
                    g.label(name, 33., y + 14., 13., MUTED);
                    let mut x = 132.;
                    if let Some(rgb) = value.strip_prefix("rgb(").and_then(|s| s.strip_suffix(')'))
                    {
                        let mut parts = rgb.split(',').map(|v| v.trim().parse::<u8>());
                        if let (Some(Ok(r)), Some(Ok(b)), Some(Ok(c))) =
                            (parts.next(), parts.next(), parts.next())
                        {
                            g.block(x, y + 4., 11., 11., Color::from_rgb8(r, b, c));
                            x += 17.;
                        }
                    }
                    g.label(value, x, y + 14., 13., INK);
                    continue;
                }
                g.label(
                    line,
                    33.,
                    y + 14.,
                    13.,
                    if matches!(kind, Kind::Input) {
                        INK
                    } else {
                        color
                    },
                );
            }
            log.visible = targets;
            if max > 0 {
                let thumb = (available * rows as f64 / count as f64).max(12.);
                g.block(
                    w - 5.,
                    top + (available - thumb) * (1. - log.offset as f64 / max as f64),
                    3.,
                    thumb,
                    MUTED,
                );
            }
        }
        g.canvas.unclip();
        g.block(1., h - FOOT, w - 1., FOOT, BAR);
        g.block(
            1.,
            h - FOOT,
            w - 1.,
            1.,
            if self.focused { MINT } else { RULE },
        );
        g.label(if chat { "?" } else { ">" }, 12., h - 43., 16., MINT);
        let colors = Colors {
            back: BG,
            clear_back: BG,
            front: BAR,
            field: BAR,
            hover: RULE,
            text: INK,
            faint: MUTED,
            accent: MINT,
            selection: Color::from_rgb8(40, 86, 100),
            active: None,
            tabs: &crate::tab_color::DARK,
        };
        draw_field(
            g.canvas,
            g.fonts,
            &pane.field,
            field(w, h),
            self.focused,
            s,
            &colors,
        );
        if pane.field.text().is_empty() {
            g.label(
                if chat {
                    "Ask local model"
                } else {
                    "JavaScript or :help"
                },
                43.,
                h - 43.,
                13.,
                MUTED,
            );
        }
        g.label(
            if chat { "Send" } else { "Run" },
            w - 44.,
            h - 43.,
            13.,
            MINT,
        );
        g.block(0., h - 24., w, 24., BG);
        let status = if self.chat.pending.is_some() {
            "Thinking…"
        } else if chat {
            "Local"
        } else {
            "JS"
        };
        g.label(status, 12., h - 8., 11., MINT);
        g.label(
            &host
                .chars()
                .take(((w - 218.) / 7.).max(1.) as usize)
                .collect::<String>(),
            90.,
            h - 8.,
            11.,
            MUTED,
        );
        if log.paused {
            g.label("Logging paused", w - 110., h - 8., 11., GOLD);
        } else if log.copied {
            g.label("Copied", w - 58., h - 8., 11., MINT);
        } else if !log.entries.is_empty() {
            g.label("Click row to copy", w - 119., h - 8., 11., MUTED);
        } else {
            g.label("F12", w - 36., h - 8., 11., MUTED);
        }
        if self.shows_more {
            Self::draw_more(&mut g, &mut self.head_hits, &rest, w, self.hover);
        }
        g.block(0., 0., 1., h, RULE);
        g.canvas.finish();
    }
}

const EXAMPLES: [(&str, &str); 4] = [
    ("document.title", "Evaluate JavaScript"),
    (":inspect body", "Box and computed CSS"),
    (":overflow", "Find wide elements"),
    (":help", "All commands"),
];

impl Browser {
    pub(in crate::browser) fn draw_devtools(&mut self) {
        let width = self.tabs.devtools_width();
        if width == 0 {
            return;
        }
        let room = self.room();
        let height = (room.height - room.top).max(1.) as u32;
        let panel = self.devtools.as_mut().unwrap();
        if std::mem::take(&mut panel.shot) {
            let log = panel.console.log.clone();
            self.save_viewport(&log);
        }
        let panel = self.devtools.as_mut().unwrap();
        let url = self.tabs.url();
        let host = url
            .as_ref()
            .and_then(|url| url.host_str())
            .unwrap_or("No host");
        panel.paint(width, height, room.scale, host);
        panel
            .canvas
            .show(room.width as i32 - width as i32, room.top as i32);
    }

    /// The latest of what the panel has written, for screen readers.
    pub(in crate::browser) fn devtools_lines(&self) -> Vec<String> {
        const MOST: usize = 20;
        let Some(panel) = self.devtools.as_ref().filter(|panel| panel.front_part().is_none())
        else {
            return Vec::new();
        };
        let pane = if panel.front == Front::Chat { &panel.dialog } else { &panel.console };
        let log = pane.log.0.borrow();
        let skipped = log.entries.len().saturating_sub(MOST);
        log.entries.iter().skip(skipped).map(|(_, text)| text.to_string()).collect()
    }

    /// What the panel has, for the Tab key and for screen readers. The places are those of
    /// `press_devtools`. The first one is what is typed goes to: a text box, or the tool that shows.
    pub(in crate::browser) fn devtools_parts(&self) -> Vec<Part> {
        let (Some(p), width) = (&self.devtools, self.tabs.devtools_width()) else {
            return Vec::new();
        };
        if width == 0 {
            return Vec::new();
        }
        let room = self.room();
        let corner = Point::new(room.width - f64::from(width), room.top);
        let (w, h) = (f64::from(width) / room.scale, (room.height - room.top) / room.scale);
        let mut parts = Vec::new();
        let mut add = |id, kind, name: &str, place: [f64; 4]| {
            // Room for the ring between neighbours.
            let place = Rect::new(place[0], place[1], place[2], place[3]).inset(-4.);
            parts.push(Part::new(id, kind, name, place, corner, room.scale));
        };
        let button = PartKind::Button;
        for (id, is_front, name, place) in p.head_parts() {
            let kind = is_front.map_or(PartKind::Button, PartKind::Radio);
            add(id, kind, name, [place.x0, place.y0, place.x1, place.y1]);
        }
        if let Some((name, place)) = p.front_part() {
            // Its own parts are for its own keys.
            let tool = Part::new(0, PartKind::Text, name, place, corner, room.scale);
            parts.insert(0, tool);
            return parts;
        }
        let is_chat = p.front == Front::Chat;
        let pane = if is_chat { &p.dialog } else { &p.console };
        let log = pane.log.0.borrow();
        if is_chat {
            let result = &p.console.log.0.borrow().result;
            if p.chat.attachment.is_some() {
                add(20, button.clone(), "Take back the attached result", [0., 40., 150., 76.]);
            } else if result.is_some() {
                add(20, button.clone(), "Attach result", [0., 40., 150., 76.]);
            }
            if p.chat.pending.is_some() {
                add(21, button.clone(), "Stop", [w - 150., 40., w, 76.]);
            } else if p.chat.proposal.is_some() {
                add(21, button.clone(), "Review command", [w - 150., 40., w, 76.]);
            } else {
                add(21, button.clone(), "Clear", [w - 150., 40., w, 76.]);
            }
        } else {
            add(22, PartKind::Check(p.picking), "Inspect", [0., 40., 90., 76.]);
            add(23, button.clone(), "Overflow", [90., 40., 180., 76.]);
            add(24, button.clone(), "Shot", [180., 40., 250., 76.]);
            if w > 346. && log.result.is_some() {
                add(25, button.clone(), "Copy result", [w - 110., 40., w, 76.]);
            }
            for (id, name, filter, from, to) in [
                (26, "All", Filter::All, 0., 67.),
                (27, "Warnings", Filter::Warnings, 67., 143.),
                (28, "Errors", Filter::Errors, 143., 219.),
            ] {
                add(id, PartKind::Radio(log.filter == filter), name, [from, 76., to, 107.]);
            }
            let name = if log.paused { "Resume" } else { "Pause" };
            add(29, button.clone(), name, [w - 68., 76., w, 107.]);
            add(32, button.clone(), "Clear", [w - 116., 76., w - 68., 107.]);
        }
        let top = if is_chat { 85. } else { TOP };
        add(31, PartKind::Text, "Output", [0., top, w, (h - FOOT).max(top + 9.)]);
        let name = if is_chat { "Send" } else { "Run" };
        add(30, button, name, [w - 55., h - FOOT, w, h - 24.]);
        if let Some(output) = parts.iter_mut().find(|part| part.id == 31) {
            // Entries over several lines are there once for each.
            let mut entries: Vec<&str> = log.visible.iter().map(|entry| &**entry).collect();
            entries.dedup();
            output.value = entries.join("\n");
        }
        let name = if is_chat { "Ask local model" } else { "JavaScript or :help" };
        parts.insert(0, Part::field(0, name, &pane.field, field(w, h), corner, room.scale));
        parts
    }

    pub(in crate::browser) fn picking_element(&self) -> bool {
        self.devtools.as_ref().is_some_and(|p| p.picking) && self.tabs.devtools_width() > 0
    }

    pub(in crate::browser) fn on_devtools(&self) -> bool {
        self.devtools.is_some()
            && self.tabs.devtools_width() > 0
            && self.cursor.x
                >= self
                    .window
                    .inner_size()
                    .width
                    .saturating_sub(self.tabs.panel_width() + self.tabs.devtools_width()) as f32
            && self.panel_part().is_none()
            && self.cursor.y >= self.tabs.strip_height() as f32
    }

    pub(in crate::browser) fn press_devtools(&mut self, button: MouseButton) -> bool {
        if self.devtools.is_none()
            || self.printing.is_some()
            || self.import.is_some()
            || self.shown_password_window().is_some()
            || self.shown_passkey_window().is_some()
            || overlay(&mut self.overlays, &self.tabs).is_some()
        {
            return false;
        }
        if !self.on_devtools() {
            if self.devtools.as_ref().is_some_and(|p| p.picking)
                && button == MouseButton::Left
                && self.is_on_page_area()
            {
                self.inspect_at(self.tabs.on_page(self.cursor));
                return true;
            }
            if self.devtools.as_ref().is_some_and(|panel| panel.focused) {
                self.blur_dock();
                if let Some(page) = self.tabs.page() {
                    page.set_focused(!self.is_address_focused && self.focus.is_none());
                }
                self.update_ime();
                self.window.request_redraw();
            }
            return false;
        }
        if button != MouseButton::Left {
            return true;
        }
        self.close_find_bar();
        if self.is_address_focused {
            self.focus_address(false);
        }
        if let Some(page) = self.tabs.page() {
            page.set_focused(false);
        }
        let room = self.room();
        let w = self.tabs.devtools_width() as f64 / room.scale;
        let h = (room.height - room.top) / room.scale;
        let x = (self.cursor.x as f64 - room.width) / room.scale + w;
        let y = (self.cursor.y as f64 - room.top) / room.scale;
        let p = self.devtools.as_mut().unwrap();
        p.focused = true;
        p.dirty = true;
        self.window.request_redraw();
        if self.press_dock() {
            self.update_ime();
            return true;
        }
        let p = self.devtools.as_mut().unwrap();
        let is_chat = p.front == Front::Chat;
        p.pane().log.0.borrow_mut().copied = false;
        let mut run = None;
        if y < 76. {
            if is_chat {
                if x < 150. {
                    if p.chat.attachment.take().is_none() {
                        p.chat.attachment = p.console.log.0.borrow().result.clone();
                    }
                } else if x > w - 150. {
                    if p.chat.pending.take().is_some() {
                        p.chat.messages.pop();
                        p.dialog.log.add(Kind::Hint, "Stopped");
                    } else if let Some(command) = p.chat.proposal.take() {
                        p.console.field.set(&command);
                        p.console
                            .log
                            .add(Kind::Hint, &format!("Review before running\n{command}"));
                        p.front = Front::Console;
                    } else {
                        p.chat = Default::default();
                        p.dialog = Default::default();
                    }
                }
            } else if x < 90. {
                self.start_picking();
                return true;
            } else if x < 180. {
                run = Some(":overflow");
            } else if x < 250. {
                run = Some(":shot");
            } else if w > 346. && x > w - 110. {
                let mut log = p.console.log.0.borrow_mut();
                if let Some(text) = &log.result {
                    super::super::copy(text);
                    log.copied = true;
                }
            }
        } else if !is_chat && y < 107. && x > w - 116. && x <= w - 68. {
            p.console.clear_output();
            self.tabs.console.replace(Some(p.console.log.clone()));
        } else if !is_chat && y < 107. {
            let mut log = p.console.log.0.borrow_mut();
            if x > w - 68. {
                log.paused = !log.paused;
            } else if x < 219. {
                log.filter = if x < 67. {
                    Filter::All
                } else if x < 143. {
                    Filter::Warnings
                } else {
                    Filter::Errors
                };
                log.offset = 0;
            }
        } else if y >= h - FOOT {
            if x > w - 55. && y < h - 24. {
                self.submit_devtools();
                return true;
            } else if field(w, h).contains((x, y)) {
                let pane = if is_chat {
                    &mut p.dialog
                } else {
                    &mut p.console
                };
                let pos =
                    field_position(&mut p.fonts, &pane.field, field(w, h), true, room.scale, x);
                pane.field.move_to(pos, self.modifiers.shift_key());
            }
        } else if !is_chat
            && p.console.log.0.borrow().entries.is_empty()
            && y >= 154.
            && let Some((example, _)) = EXAMPLES.get(((y - 154.) / 34.) as usize)
        {
            run = Some(*example);
        } else {
            let top = if is_chat { 85. } else { TOP };
            let mut log = p.pane().log.0.borrow_mut();
            if y >= top
                && let Some(text) = log.visible.get(((y - top) / ROW) as usize)
            {
                super::super::copy(text);
                log.copied = true;
            }
        }
        self.update_ime();
        self.window.request_redraw();
        if let Some(command) = run {
            // Leave the draft and keyboard history alone.
            self.devtools
                .as_ref()
                .unwrap()
                .console
                .log
                .add(Kind::Input, command);
            self.run_devtools(command);
        }
        true
    }
}
