//! Makes a scene, another one each time: out of what somebody feels and likes, the hour, the season
//! and the moon that is out tonight.
//!
//! There is no list of scenes. The lights in `lights.txt` are mixed and turned, and each place has
//! ranges and not numbers. A language model can write the same descriptions, see `look`.

use std::f32::consts::TAU;
use std::sync::LazyLock;

use super::Mood;
use super::look::*;
use super::things::{THINGS, When};
use super::Stage;

/// What words can be about. Each has a few words that `classify` measures others against.
pub const TOPICS: [&str; Place::ALL.len() + 1] = [
    "ocean beach sea sailing surfing surf island fishing wave coast shore swim swimming boat ship whale dolphin",
    "mountain climbing hiking hike hiked climb climbed summit lake alps kayak canoe",
    "flower garden gardening spring meadow horse farm tulip rose picnic butterfly bee planted",
    "snow snowing snowy skiing ski skied snowboarding winter christmas ice sledding snowman",
    "desert canyon cactus sahara dune camel",
    "city downtown skyline nightlife concert party subway",
    "forest woods tree camping mushroom deer fox",
    "space rocket stars astronomy nasa planet astronaut telescope galaxy spaceship",
];
/// The last of them is no place.
const SPACE: usize = Place::ALL.len();

const LIGHTS: &str = include_str!("lights.txt");

/// Everything that a scene is made from.
#[derive(Clone, Copy, Debug, Default)]
pub struct Ground {
    /// How much there is of each mood, which is 1 together. All 0 if nobody has said anything.
    pub feelings: [f32; Mood::ALL.len()],
    /// How much it is about each topic, from 0 to 1.
    pub topics: [f32; TOPICS.len()],
    /// Which of `THINGS` it is about.
    pub thing: Option<usize>,
    pub when: When,
    pub hour: u32,
    /// From 1 to 12.
    pub month: u32,
    /// How much of the moon is lit.
    pub moon: f32,
    /// A dark browser gets no bright sky.
    pub is_dark: bool,
    /// Whether it has to be a fine day.
    pub is_fair: bool,
    /// Where the scene before this one was.
    pub last: Option<Place>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Place {
    Sea,
    Lake,
    Meadow,
    Snow,
    Desert,
    City,
    Forest,
}

impl Place {
    /// In the order of `TOPICS`.
    const ALL: [Self; 7] =
        [Self::Sea, Self::Lake, Self::Meadow, Self::Snow, Self::Desert, Self::City, Self::Forest];
}

/// Numbers that nobody has to guess, only to be different each time.
pub struct Dice(u64);

impl Dice {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn roll(&mut self) -> f32 {
        // SplitMix64.
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((mixed ^ (mixed >> 31)) >> 40) as f32 / (1u64 << 24) as f32
    }

    fn between(&mut self, least: f32, most: f32) -> f32 {
        least + (most - least) * self.roll()
    }

    fn is(&mut self, chance: f32) -> bool {
        self.roll() < chance
    }

    /// One of them, the heavier the likelier.
    fn weigh(&mut self, weights: &[f32]) -> usize {
        let mut left = self.roll() * weights.iter().sum::<f32>();
        for (index, weight) in weights.iter().enumerate() {
            left -= weight;
            if left < 0.0 {
                return index;
            }
        }
        weights.iter().rposition(|weight| *weight > 0.0).unwrap_or(0)
    }
}

struct Light {
    /// None is that of a time of day.
    mood: Option<usize>,
    look: Look,
}

static ALL_LIGHTS: LazyLock<Vec<Light>> = LazyLock::new(|| {
    let read = |text: &str| {
        let (name, text) = text.split_once('\n').expect("a name");
        let mood = Mood::ALL.iter().position(|mood| format!("{mood:?}").eq_ignore_ascii_case(name));
        Light { mood, look: Description::read(text).look }
    };
    LIGHTS.split("\n\n").map(read).collect()
});

/// The first light of a day, for somebody who has a hard time.
pub fn dawn() -> Look {
    ALL_LIGHTS[1].look
}

pub struct Made {
    pub place: Place,
    pub stage: Stage,
    pub description: Description,
    /// How many seconds the water takes to come and go.
    pub tide_takes: f32,
}

pub fn make(ground: &Ground, dice: &mut Dice) -> Made {
    let Ground { feelings, topics, month, .. } = ground;
    let feels = |mood: Mood| feelings[mood as usize];
    // After a hard day, a word about the garden would sound as if nobody had listened.
    let hard = feels(Mood::Sad) + feels(Mood::Angry) + feels(Mood::Stressed) + feels(Mood::Unwell);
    let thing = ground.thing.map(|thing| &THINGS[thing]).filter(|_| hard < 0.5);
    let stage = thing.map_or(Stage::Land, |thing| thing.stage);
    let mut look = light(ground, stage != Stage::Land, dice);
    let quiet = feels(Mood::Tired) + feels(Mood::Sad) + feels(Mood::Stressed) + feels(Mood::Calm) + feels(Mood::Unwell);
    let wild = feels(Mood::Excited) + feels(Mood::Bored) + feels(Mood::Angry) + feels(Mood::Happy);
    let is_winter = matches!(month, 12 | 1 | 2);
    let weights: Vec<f32> = Place::ALL
        .iter()
        .zip(topics)
        .map(|(place, topic)| {
            let plain = match place {
                Place::Sea => 1.0 + 0.5 * quiet,
                Place::Lake => 1.0 + 0.8 * quiet + 0.4 * wild,
                Place::Meadow => 0.8,
                Place::Snow => if is_winter { 0.7 } else { 0.05 },
                Place::Desert => 0.5 + 0.5 * wild - 0.3 * quiet,
                Place::City => 0.4 + 0.5 * wild - 0.3 * quiet,
                Place::Forest => 0.6 + 0.5 * quiet,
            };
            // What somebody has talked about is likely, and never certain.
            let wanted = plain + 14.0 * topic * topic;
            if ground.last == Some(*place) { wanted * 0.2 } else { wanted }
        })
        .collect();
    let place = match thing {
        Some(thing) => thing.place,
        None => Place::ALL[dice.weigh(&weights)],
    };
    build(place, ground, &mut look, dice);
    if stage != Stage::Land && !matches!(place, Place::Sea | Place::Forest) {
        // The land is only the background.
        if stage == Stage::Garden {
            look.0[FLOWERS] = 1.0;
        }
        look.0[LEAVES] = f32::from(u8::from(place != Place::Snow));
        look.0[DRY] = f32::from(u8::from(place != Place::Lake));
        look.0[TREES] = look.0[TREES].clamp(0.5, 0.8);
        look.0[PEAKS] = look.0[PEAKS].clamp(0.15, 0.40);
        if place != Place::Snow {
            look.0[SNOW] = look.0[SNOW].min(0.12);
        }
    }
    fly(&mut look, place, topics[SPACE], dice);
    let says = thing.map(|thing| thing.says.to_owned()).into_iter().collect();
    Made { place, stage, description: Description { look, says }, tide_takes: 7.0 + 4.0 * quiet - 1.5 * wild }
}

/// The sky, its light and all colours. Where something stands close, the sun is still up at night,
/// unless somebody has written of the night.
fn light(ground: &Ground, shows_thing: bool, dice: &mut Dice) -> Look {
    let &Ground { hour, is_dark, feelings, .. } = ground;
    let fits = |look: &Look| {
        let (is_night, is_low) = (look.is_night(), look.0[SUN_Y] < 0.62);
        match hour {
            _ if ground.is_fair && look.0[RAIN] > 0.0 => 0.0,
            _ if is_dark && !is_night && !is_low => 0.0,
            _ if ground.when == When::Night => f32::from(u8::from(is_night)),
            _ if ground.when == When::Low => f32::from(u8::from(is_low && !is_night)),
            _ if ground.when == When::Day && !is_dark => f32::from(u8::from(!is_low && !is_night)),
            _ if shows_thing && is_night => 0.0,
            _ if shows_thing && is_low => 1.0,
            5..8 | 17..20 if is_night => 0.15,
            5..8 | 17..20 if is_low => 1.0,
            5..20 if is_night => if is_dark { 0.6 } else { 0.02 },
            8..17 if is_low => if is_dark { 1.0 } else { 0.35 },
            8..17 => 1.0,
            5..20 => 0.2,
            _ if is_night => 1.0,
            _ if is_low => 0.06,
            _ => 0.0,
        }
    };
    let weights: Vec<f32> = ALL_LIGHTS
        .iter()
        .map(|light| {
            let wanted = match light.mood {
                Some(mood) => 0.12 + 3.0 * feelings[mood],
                None => 0.6 + feelings[Mood::Okay as usize],
            };
            fits(&light.look) * wanted
        })
        .collect();
    let base = dice.weigh(&weights);
    let mut look = ALL_LIGHTS[base].look;
    let others: Vec<f32> = ALL_LIGHTS
        .iter()
        .zip(&weights)
        .map(|(light, weight)| if light.look.is_night() == look.is_night() { weight + 0.05 } else { 0.0 })
        .collect();
    // Otherwise `others` could bring the bright sky back.
    let other = ALL_LIGHTS[dice.weigh(&others)].look;
    look.take_colours(&other, dice.between(0.0, if is_dark { 0.2 } else { 0.5 }));
    let (turn, strength) = (dice.between(-0.30, 0.30), dice.between(0.85, 1.22));
    look.shift_colours(turn, strength);
    let numbers = &mut look.0;
    // Not behind the words.
    numbers[SUN_X] = if dice.is(0.5) { dice.between(0.12, 0.34) } else { dice.between(0.66, 0.88) };
    numbers[COVER] = (numbers[COVER] * dice.between(0.6, 1.3)).clamp(0.05, 0.9);
    if ground.is_fair {
        numbers[COVER] = numbers[COVER].min(0.45);
    }
    numbers[MIST] = (numbers[MIST] * dice.between(0.6, 1.5)).min(0.8);
    numbers[SUN_SIZE] *= dice.between(0.85, 1.2);
    if numbers[MOON] > 0.0 {
        numbers[MOON] = 1.0 - ground.moon.clamp(0.08, 1.0) / 2.0;
    }
    look
}

fn build(place: Place, ground: &Ground, look: &mut Look, dice: &mut Dice) {
    let is_winter = matches!(ground.month, 12 | 1 | 2);
    let blooms = match ground.month {
        3..7 => 1.0,
        7..10 => 0.6,
        _ => 0.15,
    };
    // The ground of `lights.txt` is that of a beach. Others are as bright in the same light.
    let bright = look.rgb(SAND).iter().sum::<f32>() / 2.35;
    let soil = |look: &mut Look, color: Rgb, rock: Rgb, dice: &mut Dice| {
        let other = dice.between(0.88, 1.10);
        look.set_rgb(SAND, color.map(|part| (part * bright * other).min(1.0)));
        let hills = look.rgb(HILLS);
        look.set_rgb(HILLS, std::array::from_fn(|i| hills[i] * 0.45 + rock[i] * bright * 0.55));
    };
    let set = |look: &mut Look, at: usize, least: f32, most: f32, dice: &mut Dice| {
        look.0[at] = dice.between(least, most);
    };
    const GREY: Rgb = [0.42, 0.45, 0.50];
    match place {
        Place::Sea => {
            if dice.is(0.35) {
                set(look, PEAKS, 0.12, 0.40, dice);
                set(look, ROUGH, 0.2, 1.0, dice);
            }
        }
        Place::Lake => {
            soil(look, [0.56, 0.54, 0.43], GREY, dice);
            set(look, PEAKS, 0.32, 0.66, dice);
            set(look, ROUGH, 0.65, 1.0, dice);
            set(look, SNOW, if is_winter { 0.35 } else { 0.0 }, if is_winter { 1.0 } else { 0.42 }, dice);
            set(look, TREES, 0.3, 0.95, dice);
            set(look, MEADOW, 0.5, 1.0, dice);
            look.0[FLOWERS] = blooms * dice.between(0.0, 0.7);
            set(look, SWELL, 0.04, 0.14, dice);
        }
        Place::Meadow => {
            soil(look, [0.68, 0.67, 0.42], GREY, dice);
            look.0[DRY] = 1.0;
            look.0[MEADOW] = 1.0;
            look.0[FLOWERS] = (blooms + 0.1) * dice.between(0.4, 1.0);
            set(look, PEAKS, 0.0, 0.62, dice);
            set(look, ROUGH, 0.1, 1.0, dice);
            set(look, SNOW, 0.0, 0.34, dice);
            set(look, TREES, 0.1, 0.9, dice);
            look.0[LEAVES] = f32::from(u8::from(dice.is(0.5)));
        }
        Place::Snow => {
            soil(look, [0.80, 0.84, 0.92], [0.36, 0.42, 0.52], dice);
            look.0[DRY] = if dice.is(0.75) { 1.0 } else { 0.0 };
            look.0[SNOW] = 1.0;
            set(look, PEAKS, 0.1, 0.6, dice);
            set(look, ROUGH, 0.5, 1.0, dice);
            set(look, TREES, 0.3, 0.95, dice);
            set(look, SWELL, 0.05, 0.2, dice);
            if dice.is(0.7) {
                set(look, SNOWFALL, 0.2, 0.9, dice);
            }
        }
        Place::Desert => {
            soil(look, [0.80, 0.50, 0.31], [0.62, 0.33, 0.22], dice);
            look.0[DRY] = 1.0;
            set(look, PEAKS, 0.18, 0.5, dice);
            set(look, ROUGH, 0.5, 0.9, dice);
            set(look, STEPPED, 0.5, 1.0, dice);
            look.0[COVER] *= 0.5;
            look.0[STARS] = (look.0[STARS] * 1.4).min(1.0);
        }
        Place::City => {
            set(look, CITY, 0.55, 1.0, dice);
            if dice.is(0.3) {
                set(look, PEAKS, 0.15, 0.4, dice);
                set(look, ROUGH, 0.6, 1.0, dice);
            }
            look.0[SWELL] *= 0.6;
        }
        Place::Forest => {
            soil(look, [0.55, 0.56, 0.38], [0.30, 0.40, 0.34], dice);
            look.0[DRY] = 1.0;
            look.0[MEADOW] = 1.0;
            look.0[FLOWERS] = blooms * dice.between(0.0, 0.5);
            look.0[TREES] = 1.0;
            look.0[LEAVES] = f32::from(u8::from(dice.is(0.35)));
            set(look, PEAKS, 0.0, 0.35, dice);
            set(look, ROUGH, 0.0, 0.6, dice);
            look.0[MIST] = (look.0[MIST] + 0.15).min(0.8);
        }
    }
    if is_winter && place == Place::City && dice.is(0.5) {
        look.0[SNOW] = 1.0;
        set(look, SNOWFALL, 0.2, 0.7, dice);
    }
    if look.0[SNOW] > 0.5 || place == Place::Desert {
        look.0[RAIN] = 0.0;
    }
    if look.is_night() && matches!(place, Place::Forest | Place::Meadow) && matches!(ground.month, 5..10) {
        set(look, SPARKS, 0.3, 1.0, dice);
    }
}

/// Something in the sky now and then.
fn fly(look: &mut Look, place: Place, space: f32, dice: &mut Dice) {
    let is_clear = look.0[COVER] < 0.6 && look.0[RAIN] < 0.1;
    let side = if look.0[SUN_X] < 0.5 { 1.0 } else { -1.0 };
    let x = 0.5 + side * dice.between(0.12, 0.26);
    let mut text = String::new();
    if space > 0.35 && place != Place::Forest && dice.is(0.75) {
        // Something has just taken off behind the horizon.
        let top = dice.between(0.68, 0.86);
        let lean = side * dice.between(-0.05, 0.05);
        text = format!("streak {x} {top} to {} .40 wide .006 .028 torn .9 smoke 1 #ffb45e bright 1.3", x + lean);
    } else if look.is_night() && is_clear && dice.is(0.35 + space) {
        let (top, long) = (dice.between(0.70, 0.80), dice.between(0.12, 0.30));
        text = format!("streak {x} {top} to {} {} wide .003 .018 #cfe4ff bright .5", x + side * long, top + long * 0.7);
    }
    let mut description = Description { look: *look, says: Vec::new() };
    description.add(&text);
    *look = description.look;
}

/// How much of the moon is lit on this day, counted from a new moon that is known.
pub fn moon(days_since_2000: f64) -> f32 {
    let age = (days_since_2000 - 5.76) / 29.530_588;
    ((1.0 - (age.fract() as f32 * TAU).cos()) / 2.0).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feeling(mood: Mood) -> Ground {
        let mut ground = Ground { hour: 14, month: 6, moon: 0.5, ..Ground::default() };
        ground.feelings[mood as usize] = 1.0;
        ground
    }

    #[test]
    fn no_two_are_the_same() {
        let ground = feeling(Mood::Happy);
        let looks: Vec<Look> = (0..50).map(|seed| make(&ground, &mut Dice::new(seed)).description.look).collect();
        for (index, look) in looks.iter().enumerate() {
            assert!(!looks[..index].contains(look));
            assert!(look.numbers(1.0).iter().all(|number| number.is_finite()));
        }
        assert!(looks.iter().any(|look| look.0[DRY] == 1.0) && looks.iter().any(|look| look.0[DRY] == 0.0));
    }

    #[test]
    fn a_dark_browser_gets_no_bright_sky() {
        for mood in Mood::ALL {
            for hour in 0..24 {
                let ground = Ground { hour, is_dark: true, ..feeling(mood) };
                let look = make(&ground, &mut Dice::new(u64::from(hour))).description.look;
                assert!(look.is_night() || look.0[SUN_Y] < 0.62, "{mood:?} at {hour}");
            }
        }
    }

    #[test]
    fn what_stands_close_can_be_seen() {
        for (at, thing) in THINGS.iter().enumerate().filter(|(_, thing)| thing.stage != Stage::Land) {
            for (hour, is_dark) in (0..24).flat_map(|hour| [(hour, false), (hour, true)]) {
                let ground = Ground { hour, is_dark, thing: Some(at), ..feeling(Mood::Happy) };
                let made = make(&ground, &mut Dice::new(u64::from(hour)));
                assert!(made.stage == thing.stage && made.place == thing.place);
                assert!(!made.description.look.is_night(), "{} at {hour}", thing.says);
                let ground = Ground { when: When::Night, ..ground };
                assert!(make(&ground, &mut Dice::new(7)).description.look.is_night());
            }
        }
    }

    #[test]
    fn what_somebody_likes_shows_up() {
        let count = |topic: Option<usize>| {
            let mut ground = feeling(Mood::Happy);
            if let Some(topic) = topic {
                ground.topics[topic] = 1.0;
            }
            let looks = (0..200).map(|seed| make(&ground, &mut Dice::new(seed)).description.look);
            looks.filter(|look| look.0[STEPPED] > 0.0).count()
        };
        // The desert.
        assert!(count(Some(4)) > 150 && count(None) < 60, "{:?} {}", count(Some(4)), count(None));
    }

    #[test]
    fn the_moon_is_that_of_the_night() {
        // Full on 2026-12-24 and new on 2027-01-07.
        assert!(moon(9854.04) > 0.97, "{}", moon(9854.04));
        assert!(moon(9868.83) < 0.03, "{}", moon(9868.83));
    }
}
