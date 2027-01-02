//! What a place looks like, as the numbers that `scene.frag` draws it from, and the text that
//! describes it.
//!
//! The text is for whoever writes it, the maker in this program or a language model. It says one
//! thing per line, such as
//!
//! ```text
//! say The whole sky is yours tonight.
//! sky #0b1030 to #4a3560
//! clouds .1 #8a90b8
//! stars 1
//! moon .22 .8 size .03 #dfe8ff glow .5 full .6
//! land #6d4234 high .34 rough .75 steps 1
//! ground #6b4038 dry 1
//! streak .56 .74 to .86 .92 wide .003 .02 #cfe4ff bright .55
//! ```
//!
//! Nothing in it can run. Every number is kept within its limits, and lines that make no sense are
//! left out: a description is never wrong, only poorer.

/// How many numbers the shader gets, four to a row. They stand where its `look` has them.
pub const NUMBERS: usize = 84;
/// Longer descriptions are cut off.
const MOST_BYTES: usize = 16 * 1024;
const MOST_LETTERS: usize = 90;
const STREAKS: usize = 3;

pub type Rgb = [f32; 3];

pub(super) const HIGH: usize = 0;
pub(super) const COVER: usize = 3;
pub(super) const LOW: usize = 4;
pub(super) const STARS: usize = 7;
pub(super) const SUN: usize = 8;
pub(super) const SUN_SIZE: usize = 11;
pub(super) const CLOUD: usize = 12;
pub(super) const RAIN: usize = 15;
pub const DEEP: usize = 16;
pub(super) const SWELL: usize = 19;
pub const SHALLOW: usize = 20;
pub(super) const GLOW: usize = 23;
pub(super) const SAND: usize = 24;
pub(super) const MIST: usize = 27;
pub(super) const HILLS: usize = 28;
const TIDE: usize = 31;
pub(super) const SUN_X: usize = 32;
pub(super) const SUN_Y: usize = 33;
pub(super) const RAYS: usize = 34;
pub(super) const MOON: usize = 35;
pub(super) const PEAKS: usize = 36;
pub(super) const ROUGH: usize = 37;
pub(super) const STEPPED: usize = 38;
pub(super) const SNOW: usize = 39;
pub(super) const DRY: usize = 40;
pub(super) const MEADOW: usize = 41;
pub(super) const FLOWERS: usize = 42;
pub(super) const TREES: usize = 43;
pub(super) const LEAVES: usize = 44;
pub(super) const CITY: usize = 45;
pub(super) const SNOWFALL: usize = 46;
pub(super) const SPARKS: usize = 47;
/// The first of the streaks, each of which has 12 numbers.
const STREAK: usize = 48;

/// A bright day at the sea, for what a description leaves out.
const PLAIN: &str = "sky #3f8fc4 to #d3ecf0
clouds .42 #ffffff
sun .8 .84 size .03 #fff3d2 glow .55
sea #17606f to #5cc3bd waves .8
ground #ecc98d
land #3f7480
mist .25";

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look(pub(super) [f32; NUMBERS]);

/// A whole scene.
#[derive(Clone, Debug, PartialEq)]
pub struct Description {
    pub look: Look,
    /// A heading and a line below it, if there are any.
    pub says: Vec<String>,
}

impl Look {
    /// For the shader. `tide` is where the water is on its way up and down the sand, as an angle.
    pub fn numbers(&self, tide: f32) -> [f32; NUMBERS] {
        let mut numbers = self.0;
        numbers[TIDE] = tide;
        numbers
    }

    /// Whether it is night there.
    pub fn is_night(&self) -> bool {
        self.0[MOON] > 0.0
    }

    pub fn high(&self) -> Rgb {
        self.rgb(HIGH)
    }

    pub fn low(&self) -> Rgb {
        self.rgb(LOW)
    }

    pub fn sun(&self) -> Rgb {
        self.rgb(SUN)
    }

    pub fn rgb(&self, at: usize) -> Rgb {
        [self.0[at], self.0[at + 1], self.0[at + 2]]
    }

    pub(super) fn set_rgb(&mut self, at: usize, color: Rgb) {
        self.0[at..at + 3].copy_from_slice(&color);
    }

    /// Takes a part of the colours of another look, and leaves the rest as it is.
    pub fn take_colours(&mut self, other: &Self, part: f32) {
        for at in [HIGH, LOW, SUN, CLOUD, DEEP, SHALLOW, SAND, HILLS] {
            let (mine, theirs) = (self.rgb(at), other.rgb(at));
            self.set_rgb(at, std::array::from_fn(|i| mine[i] + (theirs[i] - mine[i]) * part));
        }
    }

    /// Turns all colours around the grey axis, by an angle, and makes them stronger or paler.
    pub fn shift_colours(&mut self, angle: f32, strength: f32) {
        let (sin, cos) = angle.sin_cos();
        for at in [HIGH, LOW, SUN, CLOUD, DEEP, SHALLOW] {
            let [red, green, blue] = self.rgb(at);
            let light = (red + green + blue) / 3.0;
            let (a, b) = ((2.0 * red - green - blue) / 3.0, (green - blue) / 3f32.sqrt());
            let (a, b) = ((a * cos - b * sin) * strength, (a * sin + b * cos) * strength);
            let side = b * 3f32.sqrt() / 2.0;
            let color = [light + a, light - a / 2.0 + side, light - a / 2.0 - side];
            self.set_rgb(at, color.map(|part| part.clamp(0.0, 1.0)));
        }
    }
}

impl Description {
    pub fn read(text: &str) -> Self {
        let mut description = Self { look: Look([0.0; NUMBERS]), says: Vec::new() };
        description.add(PLAIN);
        description.add(text);
        description
    }

    /// Changes what these lines are about.
    pub fn add(&mut self, text: &str) {
        let end = text.floor_char_boundary(MOST_BYTES);
        let mut streaks = 0;
        for line in text[..end].lines() {
            let line = line.trim();
            let Some((kind, rest)) = line.split_once(' ') else { continue };
            if kind == "say" {
                self.say(rest);
                continue;
            }
            let mut words = Words(rest.split_ascii_whitespace().peekable());
            if kind == "streak" {
                if streaks < STREAKS {
                    self.look.streak(streaks, &mut words);
                    streaks += 1;
                }
                continue;
            }
            self.look.line(kind, &mut words);
        }
    }

    fn say(&mut self, words: &str) {
        let words: String = words.chars().filter(|letter| !letter.is_control()).take(MOST_LETTERS).collect();
        let words = words.trim();
        if !words.is_empty() && self.says.len() < 2 {
            self.says.push(words.to_owned());
        }
    }
}

struct Words<'a>(std::iter::Peekable<std::str::SplitAsciiWhitespace<'a>>);

impl Words<'_> {
    fn number(&mut self, least: f32, most: f32) -> Option<f32> {
        let number: f32 = self.0.peek()?.parse().ok()?;
        self.0.next();
        number.is_finite().then(|| number.clamp(least, most))
    }

    fn color(&mut self) -> Option<Rgb> {
        let code = self.0.peek()?.strip_prefix('#')?;
        if code.len() != 6 || !code.is_ascii() {
            return None;
        }
        let part = |at: usize| Some(f32::from(u8::from_str_radix(&code[at..at + 2], 16).ok()?) / 255.0);
        let color = [part(0)?, part(2)?, part(4)?];
        self.0.next();
        Some(color)
    }
}

impl Look {
    fn line(&mut self, kind: &str, words: &mut Words) {
        // What a number without a name is, and what a colour without one is.
        let (first, color, second) = match kind {
            "sky" => (None, Some(HIGH), Some(LOW)),
            "clouds" => (Some(COVER), Some(CLOUD), None),
            "stars" => (Some(STARS), None, None),
            "sun" | "moon" => (None, Some(SUN), None),
            "sea" => (None, Some(DEEP), Some(SHALLOW)),
            "ground" => (None, Some(SAND), None),
            "land" => (None, Some(HILLS), None),
            "mist" => (Some(MIST), None, None),
            "rain" => (Some(RAIN), None, None),
            "snow" => (Some(SNOWFALL), None, None),
            "sparks" => (Some(SPARKS), None, None),
            "trees" => (Some(TREES), None, None),
            "city" => (Some(CITY), None, None),
            _ => return,
        };
        if matches!(kind, "sun" | "moon") {
            self.0[MOON] = if kind == "moon" { 0.5 } else { 0.0 };
            self.0[RAYS] = 0.0;
            if let (Some(x), Some(y)) = (words.number(0.02, 0.98), words.number(0.3, 0.97)) {
                (self.0[SUN_X], self.0[SUN_Y]) = (x, y);
            }
        }
        if let Some(at) = first
            && let Some(number) = words.number(0.0, 1.0)
        {
            self.0[at] = number;
        }
        let mut next = color;
        // The limit only keeps nonsense from taking long.
        for _ in 0..24 {
            if let Some(color) = words.color() {
                if let Some(at) = next {
                    self.set_rgb(at, color);
                }
                next = second;
                continue;
            }
            let Some(name) = words.0.next() else { break };
            let (at, least, most) = match name {
                "leaves" => {
                    self.0[LEAVES] = 1.0;
                    continue;
                }
                "pines" => {
                    self.0[LEAVES] = 0.0;
                    continue;
                }
                "size" => (SUN_SIZE, 0.0, 0.09),
                "glow" => (GLOW, 0.0, 1.0),
                "rays" => (RAYS, 0.0, 1.0),
                "waves" => (SWELL, 0.0, 1.5),
                "dry" => (DRY, 0.0, 1.0),
                "meadow" => (MEADOW, 0.0, 1.0),
                "flowers" => (FLOWERS, 0.0, 1.0),
                "snow" => (SNOW, 0.0, 1.0),
                "high" => (PEAKS, 0.0, 0.8),
                "rough" => (ROUGH, 0.0, 1.0),
                "steps" => (STEPPED, 0.0, 1.0),
                "full" => {
                    if let Some(full) = words.number(0.0, 1.0)
                        && self.is_night()
                    {
                        self.0[MOON] = 1.0 - full / 2.0;
                    }
                    continue;
                }
                _ => continue,
            };
            if let Some(number) = words.number(least, most) {
                self.0[at] = number;
            }
        }
    }

    fn streak(&mut self, index: usize, words: &mut Words) {
        let mut numbers = [0.5, 0.8, 0.7, 0.9, 0.004, 0.01, 0.0, 0.0, 1.0, 1.0, 1.0, 0.5];
        let mut at = 0;
        for _ in 0..24 {
            if let Some(color) = words.color() {
                numbers[8..11].copy_from_slice(&color);
                continue;
            }
            let (least, most) = match at {
                0..4 => (-0.2, 1.2),
                4 | 5 => (0.001, 0.08),
                _ => (0.0, 1.0),
            };
            if let Some(number) = words.number(least, most) {
                numbers[at] = number;
                at = (at + 1).min(7);
                continue;
            }
            match words.0.next() {
                Some("to") => at = 2,
                Some("wide") => at = 4,
                Some("torn") => at = 6,
                Some("smoke") => at = 7,
                Some("bright") => {
                    if let Some(number) = words.number(0.0, 1.5) {
                        numbers[11] = number;
                    }
                }
                Some(_) => {}
                None => break,
            }
        }
        self.0[STREAK + index * 12..][..12].copy_from_slice(&numbers);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_description_is_read() {
        let text = "say Hello.\nsay There.\nsay No more.\nsky #000000 to #ffffff\nmoon .2 .8 size .05 full 0\n\
            ground #ff0000 dry 1 snow .5\ntrees .7 leaves\nsnow .4\nstreak .1 .2 to .3 .4 wide .01 .02 #00ff00 bright 1.2";
        let Description { look, says } = Description::read(text);
        assert_eq!(says, ["Hello.", "There."]);
        assert_eq!((look.high(), look.low()), ([0.0; 3], [1.0; 3]));
        assert_eq!((look.0[SUN_X], look.0[SUN_Y], look.0[SUN_SIZE], look.0[MOON]), (0.2, 0.8, 0.05, 1.0));
        assert_eq!((look.0[DRY], look.0[SNOW], look.0[TREES], look.0[LEAVES], look.0[SNOWFALL]), (1.0, 0.5, 0.7, 1.0, 0.4));
        assert_eq!(look.0[STREAK..][..12], [0.1, 0.2, 0.3, 0.4, 0.01, 0.02, 0.0, 0.0, 0.0, 1.0, 0.0, 1.2]);
        assert!(look.is_night());
    }

    #[test]
    fn nonsense_does_no_harm() {
        let plain = Description::read("");
        for text in ["sky", "sky #zzzzzz #12 to", "sun nan inf", "fly 3", "\0\0 \u{1F600} x", "streak", "say \u{7}"] {
            let read = Description::read(text).look;
            assert!(read.0.iter().all(|number| number.is_finite()), "{text}");
        }
        assert_eq!(Description::read("sun 1e39 -5 size 99").look.0[SUN_SIZE], 0.09);
        assert_eq!(Description::read("say \u{7}"), plain);
        // Within the limits whatever the numbers are.
        let huge = Description::read(&"clouds 1e9 stars -4\nland high 1e30 rough 7\n".repeat(3000)).look;
        assert!(huge.0[PEAKS] <= 0.8 && huge.0[COVER] <= 1.0);
    }

    #[test]
    fn colours_stay_colours() {
        let mut look = Description::read("").look;
        let before = look;
        look.shift_colours(0.0, 1.0);
        assert!(look.0.iter().zip(before.0).all(|(a, b)| (a - b).abs() < 1e-5));
        look.shift_colours(2.0, 3.0);
        assert!(look.0[..32].iter().all(|part| (0.0..=1.0).contains(part)));
    }
}
