//! What the movement of the mouse says about whether the link under it is about to be opened. It is
//! followed in steps of a sixtieth of a second, both here and when the model is trained
//! (`tools/next-page`), so that both see the same.

use std::collections::VecDeque;

/// How many numbers the model gets.
pub const INPUTS: usize = 9;
pub type Inputs = [f32; INPUTS];

const STEP: f64 = 1.0 / 60.0;
/// Older movements say nothing any more. After a longer rest, the steps begin anew.
const LONGEST_GAP: f64 = 3.0;
/// Slower than this, in pixels a second, the hand rests.
const RESTS: f32 = 15.0;

/// Follows the mouse. Times are in seconds and only go forward. Places are in pixels of pages.
pub struct Hand {
    /// Movements that no step has come to yet.
    moves: VecDeque<(f64, f32, f32)>,
    /// Where it was at the last seven steps, the newest first.
    places: [(f32, f32); 7],
    at: Option<f64>,
    peak: f32,
    from: (f32, f32),
    moves_since: f64,
    over_since: Option<f64>,
}

impl Hand {
    pub const fn new() -> Self {
        Self {
            moves: VecDeque::new(),
            places: [(0.0, 0.0); 7],
            at: None,
            peak: 0.0,
            from: (0.0, 0.0),
            moves_since: 0.0,
            over_since: None,
        }
    }

    pub fn moved(&mut self, time: f64, x: f32, y: f32) {
        if self.at.is_none_or(|at| time - at > LONGEST_GAP) {
            let last = self.moves.back().map_or(self.places[0], |last| (last.1, last.2));
            let start = if self.at.is_none() { (x, y) } else { last };
            *self = Self {
                places: [start; 7],
                at: Some(time),
                from: start,
                moves_since: time,
                over_since: self.over_since,
                ..Self::new()
            };
        }
        self.moves.push_back((time, x, y));
        self.advance(time);
    }

    /// The mouse has come to a link, or to none.
    pub fn over(&mut self, time: f64, is_link: bool) {
        self.over_since = is_link.then_some(time);
    }

    /// Takes the steps until now.
    fn advance(&mut self, now: f64) {
        let Some(mut at) = self.at else { return };
        while at + STEP <= now {
            at += STEP;
            let mut place = self.places[0];
            while let Some(&(time, x, y)) = self.moves.front()
                && time <= at
            {
                place = (x, y);
                self.moves.pop_front();
            }
            self.places.rotate_right(1);
            self.places[0] = place;
            let (speed, before) = self.speeds();
            if speed < RESTS {
                if at - self.moves_since > 0.25 && self.peak > 0.0 && before < RESTS {
                    self.from = place;
                    self.peak = 0.0;
                }
                self.moves_since = at;
            }
            self.peak = self.peak.max(speed);
        }
        self.at = Some(at);
    }

    /// Of the last two steps, and of the four before them.
    fn speeds(&self) -> (f32, f32) {
        let speed = |from: usize, to: usize| {
            let (a, b) = (self.places[from], self.places[to]);
            (b.0 - a.0).hypot(b.1 - a.1) / ((from - to) as f32 * STEP as f32)
        };
        (speed(2, 0), speed(6, 2))
    }

    /// What the model wants to know, if the mouse is over a link. `visits` is how often it has come
    /// to this link, with this time.
    pub fn look(&mut self, now: f64, visits: u32) -> Option<Inputs> {
        self.advance(now);
        let over = (now - self.over_since?).clamp(0.0, 3.0) as f32;
        let (speed, before) = self.speeds();
        let (x, y) = self.places[0];
        Some([
            over,
            (over + 0.02).ln(),
            (speed + 5.0).ln(),
            (before + 5.0).ln(),
            (self.peak + 5.0).ln(),
            (x - self.from.0).hypot(y - self.from.1).min(1500.0) / 500.0,
            visits.min(4) as f32,
            ((now - self.moves_since).clamp(0.0, 3.0)) as f32,
            f32::from(u8::from(visits > 1)),
        ])
    }
}
