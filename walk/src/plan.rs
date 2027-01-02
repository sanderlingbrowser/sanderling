//! The building language: short texts that say what a building is like. A person or a model writes
//! them, and `shapes` grows a building from one. Ranges (`2..3`) and choices (`gable|hip|hip`) are
//! settled by each building's own seed, so a street of one description still has no two houses alike.
//!
//! ```text
//! building cottage
//!   front 6..8
//!   floors 1..2 high 3.1..3.6
//!   wall boards paint|#8a5d47
//!   roof gable pitch 32..42 shingles
//!   60% porch wide 1 deep 1.8 posts 4
//! ```
//!
//! A line may begin with how likely it is. All sizes are metres, and places along a front run from
//! -0.5 at its left end to 0.5. The text only ever becomes numbers within limits: an unknown word is
//! reported and its line left out.

/// The words of the language.
macro_rules! words {
    ($($name:ident = $text:literal,)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Word { $($name,)* }
        const WORDS: &[(&str, Word)] = &[$(($text, Word::$name),)*];
    };
}
words! {
    // What a line is about.
    Front = "front", Size = "size", Floors = "floors", Base = "base", Wall = "wall", Trim = "trim",
    Roof = "roof", Crown = "crown", Cornice = "cornice", Windows = "windows", Side = "side",
    Bay = "bay", Door = "door", Porch = "porch", Shop = "shop", Awning = "awning", Turret = "turret",
    Part = "part", Arcade = "arcade", Columns = "columns", Gates = "gates", Chimney = "chimney",
    Clock = "clock", Dormers = "dormers", Bands = "bands", Fence = "fence", Flag = "flag",
    Gun = "gun", Pediment = "pediment", Figure = "figure", Sign = "sign", Advert = "advert",
    Bills = "bills", Balcony = "balcony", Pipes = "pipes", Tank = "tank", Piles = "piles",
    Pilasters = "pilasters", Cross = "cross", Stairs = "stairs", Skylight = "skylight",
    // What something is made of.
    Boards = "boards", Bare = "bare", Shingles = "shingles", Brick = "brick", Stone = "stone",
    Plaster = "plaster", Iron = "iron", Tar = "tar", Slate = "slate", Earth = "earth",
    Grass = "grass", Copper = "copper", Painted = "painted", Glass = "glass",
    // Forms.
    Flat = "flat", Gable = "gable", Hip = "hip", Mansard = "mansard", Shed = "shed", Dome = "dome",
    Cone = "cone", Spire = "spire", None = "none", Along = "along", Slanted = "slanted",
    Square = "square", Round = "round", Arched = "arched", Pointed = "pointed", Plain = "plain",
    Hooded = "hooded", Double = "double", Recessed = "recessed", Picket = "picket",
    Hedge = "hedge", Left = "left", Right = "right", Back = "back", Corner = "corner",
    // Names of numbers.
    High = "high", Wide = "wide", Deep = "deep", Every = "every", At = "at", From = "from",
    To = "to", Pitch = "pitch", Posts = "posts", Brackets = "brackets", Count = "count",
    Turn = "turn", Out = "out", Steps = "steps",
    // Colours that the town or the building settles.
    Paint = "paint", Darker = "darker", White = "white", Cream = "cream",
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Value {
    Number(f32, f32),
    Word(Word),
    /// Red, green and blue, as they are written.
    Color(u32),
}

/// One or several values, of which a building takes one.
#[derive(Clone, Debug)]
struct Choice(Vec<Value>);

#[derive(Clone, Debug)]
struct Line {
    chance: f32,
    about: Word,
    choices: Vec<Choice>,
    /// What is painted on a sign.
    texts: Vec<String>,
}

/// The description of a kind of building, or of a single one.
#[derive(Clone, Debug)]
pub struct Plan {
    pub name: String,
    /// The building itself, then what is beside or on it. Each part begins with its `part` line.
    parts: Vec<Vec<Line>>,
}

/// A building's own luck.
#[derive(Clone, Copy)]
pub struct Dice(u32);

impl Dice {
    pub fn new(seed: f32, more: u32) -> Self {
        Self(
            seed.to_bits().wrapping_mul(0x9E37_79B1) ^ more.wrapping_mul(0x85EB_CA77) ^ 0x5bd1_e995,
        )
    }

    pub fn roll(&mut self) -> f32 {
        self.0 = self.0.wrapping_add(0x9E37_79B9);
        let mut n = self.0;
        n = (n ^ (n >> 16)).wrapping_mul(0x21f0_aaad);
        n = (n ^ (n >> 15)).wrapping_mul(0x735a_2d97);
        ((n ^ (n >> 15)) >> 8) as f32 / (1 << 24) as f32
    }

    pub fn between(&mut self, a: f32, b: f32) -> f32 {
        a + (b - a) * self.roll()
    }
}

/// A line as one building has it.
pub struct Said<'a> {
    pub about: Word,
    values: [Option<Value>; MOST_VALUES],
    texts: &'a [String],
    pub dice: Dice,
}

impl Said<'_> {
    fn values(&self) -> impl Iterator<Item = Value> {
        self.values.iter().map_while(|value| *value)
    }

    pub fn has(&self, word: Word) -> bool {
        self.values().any(|value| value == Value::Word(word))
    }

    /// The first of these words that is there.
    pub fn one_of(&self, words: &[Word]) -> Option<Word> {
        self.values().find_map(|value| match value {
            Value::Word(word) if words.contains(&word) => Some(word),
            _ => None,
        })
    }

    /// The number after a word.
    pub fn after(&self, word: Word) -> Option<f32> {
        let at = self.values().position(|value| value == Value::Word(word))?;
        self.values.get(at + 1).and_then(|value| match value {
            Some(Value::Number(n, _)) => Some(*n),
            _ => None,
        })
    }

    /// The two numbers after a word.
    pub fn values_after(&self, word: Word) -> Option<glam::Vec2> {
        let at = self.values().position(|value| value == Value::Word(word))?;
        let number = |n: usize| match self.values.get(n) {
            Some(Some(Value::Number(n, _))) => Some(*n),
            _ => None,
        };
        Some(glam::Vec2::new(number(at + 1)?, number(at + 2)?))
    }

    /// The number after a word, within limits.
    pub fn number(&self, word: Word, other: f32, least: f32, most: f32) -> f32 {
        self.after(word).unwrap_or(other).clamp(least, most)
    }

    /// The numbers with which the line begins.
    pub fn first(&self, n: usize) -> Option<f32> {
        match self.values.get(n) {
            Some(Some(Value::Number(n, _))) => Some(*n),
            _ => None,
        }
    }

    pub fn color(&self) -> Option<Value> {
        self.values().find(|value| {
            use Word::{Cream, Darker, Paint, White};
            matches!(
                value,
                Value::Color(_) | Value::Word(Paint | Darker | White | Cream)
            )
        })
    }

    /// One of its texts.
    pub fn text(&mut self) -> Option<&str> {
        let n = (self.dice.roll() * self.texts.len() as f32) as usize;
        self.texts.get(n).map(String::as_str)
    }
}

const MOST_VALUES: usize = 20;
/// The most that a town or a building may say.
const MOST_LINES: usize = 60;
const MOST_PARTS: usize = 40;

impl Plan {
    pub fn named(name: &str) -> Self {
        Self {
            name: name.to_string(),
            parts: vec![Vec::new()],
        }
    }

    /// Adds a line to the description.
    pub fn say(&mut self, text: &str) -> Result<(), String> {
        let line = Line::read(text)?;
        if line.about == Word::Part {
            if self.parts.len() == MOST_PARTS {
                return Err("a building has at most 40 parts".into());
            }
            self.parts.push(Vec::new());
        }
        if let Some(part) = self.parts.last_mut() {
            if part.len() == MOST_LINES {
                return Err("a part has at most 60 lines".into());
            }
            part.push(line);
        }
        Ok(())
    }

    /// What a building with this seed has, part by part.
    pub fn parts(&self, seed: f32) -> impl Iterator<Item = impl Iterator<Item = Said<'_>>> {
        self.parts
            .iter()
            .enumerate()
            .map(move |(part, lines)| said(lines, seed, part))
    }

    /// All texts that lines about something can show.
    pub fn texts(&self, word: Word) -> impl Iterator<Item = &str> {
        let lines = self.parts.iter().flatten();
        lines
            .filter(move |line| line.about == word)
            .flat_map(|line| line.texts.iter().map(String::as_str))
    }

    /// The first line about something in the building itself.
    pub fn about(&self, seed: f32, word: Word) -> Option<Said<'_>> {
        let lines = self.parts.first()?;
        lines
            .iter()
            .enumerate()
            .filter(|(_, line)| line.about == word)
            .find_map(|(n, line)| line.settle(seed, n as u32))
    }

    /// Its size in metres, if the text gives one.
    pub fn size(&self, seed: f32) -> Option<(f32, f32)> {
        let said = self.about(seed, Word::Size)?;
        Some((
            said.first(0)?.clamp(1., 400.),
            said.first(1)?.clamp(1., 400.),
        ))
    }
}

fn said(lines: &[Line], seed: f32, part: usize) -> impl Iterator<Item = Said<'_>> {
    lines
        .iter()
        .enumerate()
        .filter_map(move |(n, line)| line.settle(seed, (part * 1000 + n) as u32))
}

impl Line {
    fn read(text: &str) -> Result<Self, String> {
        let mut line = Self {
            chance: 1.,
            about: Word::None,
            choices: Vec::new(),
            texts: Vec::new(),
        };
        let mut about = None;
        for token in tokens(text) {
            match token {
                Token::Text(text) => line.texts.push(text.chars().take(60).collect()),
                Token::Plain(plain) => {
                    if about.is_none() && line.choices.is_empty() {
                        if let Some(part) = plain.strip_suffix('%') {
                            let part: f32 = part.parse().map_err(|_| wrong(plain))?;
                            line.chance = (part / 100.).clamp(0., 1.);
                        } else {
                            about = Some(word(plain)?);
                        }
                        continue;
                    }
                    let choice = plain.split('|').map(value).collect::<Result<_, _>>()?;
                    line.choices.push(Choice(choice));
                }
            }
        }
        line.about = about.ok_or("an empty line")?;
        if line.choices.len() > MOST_VALUES {
            return Err("too many words in a line".into());
        }
        Ok(line)
    }

    fn settle(&self, seed: f32, n: u32) -> Option<Said<'_>> {
        let mut dice = Dice::new(seed, n);
        if self.chance < 1. && dice.roll() >= self.chance {
            return None;
        }
        let mut values = [None; MOST_VALUES];
        let mut last = Value::Word(self.about);
        for (value, choice) in values.iter_mut().zip(&self.choices) {
            // There are no halves of these.
            let whole = matches!(
                last,
                Value::Word(
                    Word::Floors | Word::Count | Word::Posts | Word::Brackets | Word::Steps
                )
            );
            let pick = match choice.0.len() {
                1 => 0,
                many => (dice.roll() * many as f32) as usize,
            };
            *value = choice.0.get(pick).map(|value| match *value {
                Value::Number(a, b) if a != b => {
                    let n = if whole {
                        (a + ((b - a + 1.) * dice.roll()).floor()).min(b)
                    } else {
                        dice.between(a, b)
                    };
                    Value::Number(n, n)
                }
                value => value,
            });
            last = value.unwrap_or(last);
        }
        Some(Said {
            about: self.about,
            values,
            texts: &self.texts,
            dice,
        })
    }
}

fn wrong(token: &str) -> String {
    format!("unknown word \"{token}\"")
}

fn word(token: &str) -> Result<Word, String> {
    let found = WORDS.iter().find(|(text, _)| *text == token);
    found.map(|(_, word)| *word).ok_or_else(|| wrong(token))
}

fn value(token: &str) -> Result<Value, String> {
    if let Some(color) = token.strip_prefix('#') {
        return match u32::from_str_radix(color, 16) {
            Ok(color) if token.len() == 7 => Ok(Value::Color(color)),
            _ => Err(wrong(token)),
        };
    }
    let number = |text: &str| text.parse::<f32>().ok().filter(|n| n.abs() < 10_000.);
    if let Some((a, b)) = token.split_once("..") {
        return match (number(a), number(b)) {
            (Some(a), Some(b)) => Ok(Value::Number(a.min(b), a.max(b))),
            _ => Err(wrong(token)),
        };
    }
    match number(token) {
        Some(n) => Ok(Value::Number(n, n)),
        None => word(token).map(Value::Word),
    }
}

pub(crate) enum Token<'a> {
    Plain(&'a str),
    Text(&'a str),
}

/// Words, and texts in quotes. A note begins with `//`.
pub(crate) fn tokens(line: &str) -> impl Iterator<Item = Token<'_>> {
    let mut rest = line;
    std::iter::from_fn(move || {
        rest = rest.trim_start();
        if rest.is_empty() || rest.starts_with("//") {
            return None;
        }
        if let Some(text) = rest.strip_prefix('"') {
            let end = text.find('"').unwrap_or(text.len());
            rest = text.get(end + 1..).unwrap_or("");
            return Some(Token::Text(&text[..end]));
        }
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let (token, left) = rest.split_at(end);
        rest = left;
        Some(Token::Plain(token))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(text: &str) -> Plan {
        let mut plan = Plan::named("one");
        for line in text.lines() {
            plan.say(line).unwrap();
        }
        plan
    }

    #[test]
    fn each_seed_has_its_own_house() {
        let plan = plan("floors 2..4 high 3.0..4.0\n50% porch\nroof gable|hip pitch 35");
        let mut floors = [0; 5];
        let (mut porches, mut gables) = (0, 0);
        for n in 0..1000 {
            let seed = n as f32 / 1000.;
            let said = plan.about(seed, Word::Floors).unwrap();
            floors[said.first(0).unwrap() as usize] += 1;
            assert!((3. ..=4.).contains(&said.after(Word::High).unwrap()));
            porches += plan.about(seed, Word::Porch).is_some() as u32;
            let roof = plan.about(seed, Word::Roof).unwrap();
            gables += (roof.one_of(&[Word::Gable, Word::Hip]) == Some(Word::Gable)) as u32;
            // The same seed is the same house.
            let again = plan.about(seed, Word::Floors).unwrap();
            assert_eq!(said.after(Word::High), again.after(Word::High));
        }
        assert!(floors[2..].iter().all(|&n| n > 250), "{floors:?}");
        assert!((400..600).contains(&porches) && (400..600).contains(&gables));
    }

    #[test]
    fn only_known_words_and_sane_numbers_are_taken() {
        let mut plan = Plan::named("one");
        for bad in [
            "rocket 3",
            "floors many",
            "wall #12345",
            "floors 1e9",
            "",
            "40% ",
            "roof gable|x",
        ] {
            assert!(plan.say(bad).is_err(), "{bad}");
        }
        plan.say("size 1..2 9999").unwrap();
        assert_eq!(plan.size(0.3).unwrap().1, 400.);
        plan.say("sign \"Hay & Grain\" \"Coal\" // both are made up")
            .unwrap();
        let text = plan
            .about(0.2, Word::Sign)
            .unwrap()
            .text()
            .map(str::to_string);
        assert!(matches!(text.as_deref(), Some("Hay & Grain" | "Coal")));
        for _ in 0..100 {
            let _ = plan.say("part at 1 2");
            let _ = plan.say("floors 2");
        }
        assert_eq!(plan.parts.len(), MOST_PARTS);
    }
}
