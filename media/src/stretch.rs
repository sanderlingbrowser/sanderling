//! Plays sound faster or slower without changing how high it is. Pieces of the sound are put
//! one after the other, closer together or further apart than they were, at the places where
//! they fit best (WSOLA).

pub type Frame = [f32; 2];

pub struct Stretch {
    speed: f64,
    input: Vec<Frame>,
    /// The end of the last piece, which the next one fades in over.
    tail: Vec<Frame>,
    piece: usize,
    overlap: usize,
    search: usize,
    /// The part of a frame that was left over.
    rest: f64,
}

impl Stretch {
    pub fn new(rate: u32) -> Self {
        // At lower rates the pieces would be empty, and it would never get to the end.
        let milliseconds = |time: usize| rate.max(1000) as usize * time / 1000;
        Self {
            speed: 1.0,
            input: Vec::new(),
            tail: Vec::new(),
            piece: milliseconds(50),
            overlap: milliseconds(10),
            search: milliseconds(12),
            rest: 0.0,
        }
    }

    /// For calls: it holds back only half as much, and is not quite as good.
    pub fn quick(rate: u32) -> Self {
        let mut stretch = Self::new(rate);
        for length in [&mut stretch.piece, &mut stretch.overlap, &mut stretch.search] {
            *length /= 2;
        }
        stretch
    }

    pub fn clear(&mut self) {
        self.input.clear();
        self.tail.clear();
        self.rest = 0.0;
    }

    /// How many frames went in that have not come out yet.
    pub fn waiting(&self) -> usize {
        self.input.len()
    }

    pub fn push(&mut self, frames: &[Frame], speed: f64, out: &mut impl Extend<Frame>) {
        if speed == 1.0 {
            // What waits goes first. The step between the two is short.
            out.extend(self.input.drain(..));
            self.tail.clear();
            out.extend(frames.iter().copied());
            return;
        }
        self.speed = speed;
        self.input.extend_from_slice(frames);
        let step = (self.piece - self.overlap) as f64 * self.speed;
        let mut at = 0;
        while at + self.search + self.piece + step as usize + 1 <= self.input.len() {
            let start = at + if self.tail.is_empty() { 0 } else { self.best(at) };
            let piece = &self.input[start..start + self.piece];
            let (fade, body) = piece.split_at(self.overlap);
            if self.tail.is_empty() {
                out.extend(fade.iter().copied());
            } else {
                let length = self.overlap as f32;
                out.extend(self.tail.iter().zip(fade).enumerate().map(|(at, (old, new))| {
                    let new_part = at as f32 / length;
                    [0, 1].map(|side| old[side] * (1.0 - new_part) + new[side] * new_part)
                }));
            }
            let (body, tail) = body.split_at(body.len() - self.overlap);
            out.extend(body.iter().copied());
            self.tail = tail.to_vec();
            self.rest += step;
            at += self.rest as usize;
            self.rest = self.rest.fract();
        }
        self.input.drain(..at);
    }

    /// Where near this place the sound is most like the end of the last piece.
    fn best(&self, at: usize) -> usize {
        let score = |offset: usize| {
            let candidate = &self.input[at + offset..at + offset + self.overlap];
            let (mut same, mut power) = (0.0, 1e-9);
            for (old, new) in self.tail.iter().zip(candidate).step_by(4) {
                let (old, new) = (old[0] + old[1], new[0] + new[1]);
                same += old * new;
                power += new * new;
            }
            same / f32::sqrt(power)
        };
        (0..self.search)
            .step_by(3)
            .map(|offset| (offset, score(offset)))
            .max_by(|one, other| one.1.total_cmp(&other.1))
            .map_or(0, |(offset, _)| offset)
    }
}
