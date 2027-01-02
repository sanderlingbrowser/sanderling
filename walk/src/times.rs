//! What a town was like in the year of its map: which buildings stood where, and how they looked.
//! A map does not say that. It comes from whoever knows the place, such as a large model, as a text
//! in the building language of `plan`. Without one there is a plain guess.
//!
//! ```text
//! paints #c9bfa4 #a7a392                  // colours of wooden walls, at most eight
//! adverts "KELP & CO/FINE BISCUITS"       // painted on walls, `/` begins a new line
//! lettering -122.438 37.805 -122.428 37.807   // words of the map, which are no houses
//! building cottage
//!   floors 1
//! district "Telegraph Hill" at -122.4058 37.8027 reach 380
//!   3 cottage                              // three parts of all houses there
//! elsewhere dense 0.5                     // where no district is near, by how much is built on
//!   1 cottage
//! place "Fort Mason" at -122.4265 37.8062 reach 230 grounds   // without streets inside
//!   1 cottage                              // the other shapes that the map has there
//!   one barracks at -122.4262 37.8058 turn 80   // a single building, its front to the east
//! ```

use glam::{Vec2, Vec3};

use crate::letters::Texts;
use crate::plan::{Plan, Token, Word as Say, tokens};

/// What `place` lets stand at a spot.
#[derive(Clone, Debug)]
pub struct Single {
    pub plan: u16,
    pub place: Vec2,
    /// Where its front looks, from north to the east in radians. Without one it is as the map has it.
    pub turn: Option<f32>,
}

/// How common each building is.
type Mix = Vec<(f32, u16)>;

#[derive(Clone, Debug)]
pub struct Region {
    pub name: String,
    /// Its middle and how far it reaches, in metres from the north-west corner of the map.
    pub place: Vec2,
    pub reach: f32,
    /// There are no streets in it.
    pub grounds: bool,
    mix: Mix,
}

/// Where the map has words instead of houses, from the north-west to the south-east corner.
pub type Word = (Vec2, Vec2);

#[derive(Clone, Debug)]
pub struct Times {
    pub plans: Vec<Plan>,
    pub districts: Vec<Region>,
    /// Somewhere with a name. Each shape on the map is one building there, and nothing else is built.
    pub places: Vec<Region>,
    pub singles: Vec<Single>,
    elsewhere: Vec<(f32, Mix)>,
    pub words: Vec<Word>,
    /// Colours of wooden walls, as they are written.
    pub paints: Vec<u32>,
    /// What stands on walls where a building does not say it itself.
    pub adverts: Vec<String>,
    /// All that is written anywhere.
    pub texts: Texts,
}

/// The part of the world that a map shows, from west to east and north to south, in degrees.
#[derive(Clone, Copy, Debug)]
pub struct Bounds {
    pub west: f64,
    pub south: f64,
    pub east: f64,
    pub north: f64,
    /// Metres across and down.
    pub size: Vec2,
}

impl Bounds {
    /// Maps are drawn in the projection of Mercator.
    pub fn place(&self, lon: f64, lat: f64) -> Vec2 {
        let up = |lat: f64| {
            (std::f64::consts::FRAC_PI_4 + lat.clamp(-85., 85.).to_radians() / 2.)
                .tan()
                .ln()
        };
        let x = (lon - self.west) / (self.east - self.west);
        let z = (up(self.north) - up(lat)) / (up(self.north) - up(self.south));
        Vec2::new(x as f32, z as f32) * self.size
    }
}

pub(crate) const GUESS: &str = include_str!("guess.txt");
const MOST_PLANS: usize = 400;
const MOST_REGIONS: usize = 400;

enum Section {
    Plan,
    District,
    Place,
    Elsewhere,
}

impl Default for Times {
    fn default() -> Self {
        // It has no places, so the bounds don't matter.
        let bounds = Bounds {
            west: 0.,
            south: 0.,
            east: 1.,
            north: 1.,
            size: Vec2::ONE,
        };
        let mut times = Self::bare(GUESS, &bounds).0;
        times.gather();
        times
    }
}

impl Times {
    /// Reads the description of a town, and says what it could not use. The buildings of the plain
    /// guess can be used by name.
    pub fn read(text: &str, bounds: &Bounds) -> (Self, Vec<String>) {
        let (mut times, wrong) = Self::bare(&format!("{GUESS}\nend\n{text}"), bounds);
        let paints = times.paints.len();
        if paints > 8 {
            times.paints.drain(..8);
        }
        times.paints.truncate(8);
        times.gather();
        (times, wrong)
    }

    /// Finds what has to be written. Only buildings that can stand somewhere count.
    fn gather(&mut self) {
        let mixes = self
            .districts
            .iter()
            .chain(&self.places)
            .map(|one| &one.mix);
        let mixes = mixes.chain(self.elsewhere.iter().map(|(_, mix)| mix));
        let mut used: Vec<u16> = mixes.flatten().map(|(_, plan)| *plan).collect();
        used.extend(self.singles.iter().map(|one| one.plan));
        used.sort_unstable();
        used.dedup();
        let mut texts = Texts::default();
        for plan in used {
            let plan = &self.plans[plan as usize];
            plan.texts(Say::Sign).for_each(|text| texts.sign(text));
            plan.texts(Say::Advert).for_each(|text| texts.advert(text));
        }
        self.adverts.iter().for_each(|text| texts.advert(text));
        self.texts = texts;
    }

    fn bare(text: &str, bounds: &Bounds) -> (Self, Vec<String>) {
        let mut times = Self {
            plans: Vec::new(),
            districts: Vec::new(),
            places: Vec::new(),
            singles: Vec::new(),
            elsewhere: Vec::new(),
            words: Vec::new(),
            paints: Vec::new(),
            adverts: Vec::new(),
            texts: Texts::default(),
        };
        let mut wrong = Vec::new();
        let mut section = Section::Plan;
        let mut number = 0;
        for line in text.lines().take(20_000) {
            number += 1;
            if line == "end" {
                number = 0;
                continue;
            }
            if let Err(error) = times.take(line, &mut section, bounds)
                && wrong.len() < 100
            {
                wrong.push(format!("line {number}: {error}"));
            }
        }
        (times, wrong)
    }

    fn take(&mut self, line: &str, section: &mut Section, at: &Bounds) -> Result<(), String> {
        let all: Vec<Token> = tokens(line).collect();
        let Some(Token::Plain(first)) = all.first() else {
            return Ok(());
        };
        let plain = |n: usize| match all.get(n) {
            Some(Token::Plain(text)) => Some(*text),
            _ => None,
        };
        let number = |n: usize| {
            let n: f64 = plain(n).and_then(|text| text.parse().ok())?;
            n.is_finite().then_some(n)
        };
        let after = |word: &str| {
            let n = all
                .iter()
                .position(|token| matches!(token, Token::Plain(text) if *text == word))?;
            number(n + 1).map(|value| (n, value))
        };
        let spot = || {
            let (n, lon) = after("at")?;
            Some(at.place(lon, number(n + 2)?))
        };
        let name = || {
            all.iter().find_map(|token| match token {
                Token::Text(text) => Some(text.chars().take(80).collect::<String>()),
                Token::Plain(_) => None,
            })
        };
        match *first {
            "building" => {
                let name = plain(1).ok_or("a building needs a name")?;
                if self.plans.len() == MOST_PLANS {
                    return Err("at most 400 buildings".into());
                }
                self.plans.push(Plan::named(name));
                *section = Section::Plan;
            }
            "paints" => {
                for color in all.iter().skip(1) {
                    let Token::Plain(text) = color else { continue };
                    let value = text.strip_prefix('#').filter(|text| text.len() == 6);
                    let value = value.and_then(|text| u32::from_str_radix(text, 16).ok());
                    self.paints
                        .push(value.ok_or_else(|| format!("no colour: {text}"))?);
                }
            }
            "adverts" => {
                for token in &all {
                    if let Token::Text(text) = token
                        && self.adverts.len() < 60
                    {
                        self.adverts.push(text.chars().take(90).collect());
                    }
                }
            }
            "lettering" => {
                let corner = |n| Some(at.place(number(n)?, number(n + 1)?));
                let (Some(a), Some(b)) = (corner(1), corner(3)) else {
                    return Err("lettering needs two corners".into());
                };
                if self.words.len() < 500 {
                    self.words.push((a.min(b), a.max(b)));
                }
            }
            "district" | "place" => {
                let region = Region {
                    name: name().unwrap_or_default(),
                    place: spot().ok_or("where is it?")?,
                    reach: after("reach").map_or(400., |(_, n)| n.clamp(20., 20_000.) as f32),
                    grounds: all
                        .iter()
                        .any(|token| matches!(token, Token::Plain("grounds"))),
                    mix: Vec::new(),
                };
                let (list, next) = match *first {
                    "place" => (&mut self.places, Section::Place),
                    _ => (&mut self.districts, Section::District),
                };
                if list.len() == MOST_REGIONS {
                    return Err("at most 400 of them".into());
                }
                list.push(region);
                *section = next;
            }
            "elsewhere" => {
                let dense = after("dense").map_or(0., |(_, n)| n as f32);
                self.elsewhere.push((dense, Vec::new()));
                *section = Section::Elsewhere;
            }
            "one" if !matches!(section, Section::Plan) => {
                let plan = self.plan(plain(1).unwrap_or_default())?;
                if self.singles.len() < 2000 {
                    self.singles.push(Single {
                        plan,
                        place: spot().ok_or("where is it?")?,
                        turn: after("turn").map(|(_, n)| (n as f32).to_radians()),
                    });
                }
            }
            _ if !matches!(section, Section::Plan) => {
                let weight = number(0).ok_or("how many parts of all?")?;
                let plan = self.plan(plain(1).unwrap_or_default())?;
                let mix = match section {
                    Section::District => self.districts.last_mut().map(|one| &mut one.mix),
                    Section::Place => self.places.last_mut().map(|one| &mut one.mix),
                    _ => self.elsewhere.last_mut().map(|(_, mix)| mix),
                };
                if let Some(mix) = mix {
                    mix.push((weight.clamp(0., 1000.) as f32, plan));
                }
            }
            _ => {
                let plan = self.plans.last_mut().ok_or("of which building?")?;
                plan.say(line)?;
            }
        }
        Ok(())
    }

    /// The newest building with this name.
    fn plan(&self, name: &str) -> Result<u16, String> {
        let at = self.plans.iter().rposition(|plan| plan.name == name);
        at.map(|n| n as u16)
            .ok_or_else(|| format!("no building is called \"{name}\""))
    }

    /// Which building is likely at a place. `dense` is how much of the ground around is built on,
    /// and `luck` are two numbers of 0 to 1.
    pub fn pick(&self, place: Vec2, dense: f32, luck: [f32; 2]) -> u16 {
        // The nearest district decides, and at the border of two they are mixed.
        let near = |one: &Region| {
            let far = one.place.distance(place) / one.reach.max(1.);
            (-far * far * 5.).exp()
        };
        let all: f32 = self.districts.iter().map(near).sum();
        let mut left = luck[0] * (all + 0.004);
        for one in &self.districts {
            left -= near(one);
            if left < 0.
                && let Some(plan) = draw(&one.mix, luck[1])
            {
                return plan;
            }
        }
        let guess = self.elsewhere.iter().min_by(|a, b| {
            let off = |one: &(f32, Mix)| (one.0 - dense).abs();
            off(a).total_cmp(&off(b))
        });
        guess.and_then(|(_, mix)| draw(mix, luck[1])).unwrap_or(0)
    }

    /// The place with a name that this is in.
    pub fn place(&self, at: Vec2) -> Option<&Region> {
        self.places
            .iter()
            .find(|one| one.place.distance(at) < one.reach)
    }

    pub fn is_word(&self, place: Vec2) -> bool {
        let inside = |(from, to): &Word| place.cmpge(*from).all() && place.cmple(*to).all();
        self.words.iter().any(inside)
    }

    /// A colour of wooden walls there, in linear light.
    pub fn paint(&self, luck: f32) -> Vec3 {
        let at = (luck * self.paints.len() as f32) as usize;
        light(self.paints.get(at).copied().unwrap_or(0xc9bfa4))
    }
}

impl Region {
    pub fn pick(&self, luck: f32) -> Option<u16> {
        draw(&self.mix, luck)
    }
}

fn draw(mix: &Mix, luck: f32) -> Option<u16> {
    let mut left = luck * mix.iter().map(|(weight, _)| weight).sum::<f32>();
    for (weight, plan) in mix {
        left -= weight;
        if left < 0. {
            return Some(*plan);
        }
    }
    mix.last().map(|(_, plan)| *plan)
}

/// A written colour in linear light.
pub fn light(color: u32) -> Vec3 {
    let part = |by: u32| ((color >> by & 255) as f32 / 255.).powf(2.2);
    Vec3::new(part(16), part(8), part(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOUNDS: Bounds = Bounds {
        west: 0.,
        south: 0.,
        east: 0.1,
        north: 0.1,
        size: Vec2::splat(10_000.),
    };

    #[test]
    fn the_nearest_district_decides() {
        let (times, wrong) = Times::read(
            "building hut\n floors 1\nbuilding hall\n floors 4\n\
             district \"A\" at 0.01 0.09 reach 400\n 9 hut\n 1 hall\n\
             district \"B\" at 0.03 0.09 reach 400\n 1 hall\n\
             place \"Fort\" at 0.08 0.02 reach 100\n 1 hut\n one hall at 0.08 0.02 turn 90\n\
             lettering 0.05 0.05 0.06 0.04",
            &BOUNDS,
        );
        assert!(wrong.is_empty(), "{wrong:?}");
        let name = |plan: u16| times.plans[plan as usize].name.as_str();
        let share = |x: f32, of: &str| {
            let hits = (0..1000).filter(|n| {
                let luck = [(n % 32) as f32 / 32., *n as f32 / 1000.];
                name(times.pick(Vec2::new(x, 1000.), 0.5, luck)) == of
            });
            hits.count()
        };
        assert!((850..950).contains(&share(1000., "hut")));
        assert!(share(3000., "hall") > 950);
        // Far from both, only the plain guess is left.
        assert_eq!(share(9000., "hut") + share(9000., "hall"), 0);
        assert_eq!(name(times.singles[0].plan), "hall");
        assert!(times.place(Vec2::new(8050., 8000.)).is_some());
        assert!(times.place(Vec2::new(8150., 8000.)).is_none());
        assert!(times.is_word(Vec2::new(5500., 5500.)) && !times.is_word(Vec2::splat(4900.)));
    }

    #[test]
    fn the_guess_is_written_well_and_mistakes_are_told() {
        let (_, wrong) = Times::bare(GUESS, &BOUNDS);
        assert!(wrong.is_empty(), "{wrong:?}");
        let (times, wrong) = Times::read(
            "building hut\n rocket 3\n floors 2\nplace \"X\" at 9\n 1 nothing",
            &BOUNDS,
        );
        assert_eq!(wrong.len(), 3, "{wrong:?}");
        assert!(wrong[0].starts_with("line 2:"));
        assert!(!times.paints.is_empty());
    }
}
