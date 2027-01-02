//! What the page says back: a few words that show that it has understood, and only if the picture
//! shows them too. If somebody has said nothing that can be seen, it says nothing.

use super::Stage;
use super::make::Place;
use super::objects;

pub struct Thing {
    words: &'static str,
    pub place: Place,
    /// What stands close to the eyes.
    pub stage: Stage,
    pub says: &'static str,
}

const fn thing(place: Place, stage: Stage, words: &'static str, says: &'static str) -> Thing {
    Thing { words, place, stage, says }
}

/// The first that fits counts. Somebody who does not know the words has to be able to say the same
/// of the picture: what it speaks of has to stand in it.
pub const THINGS: &[Thing] = &[
    thing(Place::Meadow, Stage::Garden, "garden gardening planted tulip rose flower", "Your garden, in full bloom."),
    thing(Place::Sea, Stage::With(&objects::SURFBOARD), "surfing surf surfed surfboard", "Your board, and the waves."),
    thing(Place::Sea, Stage::Land, "beach ocean sea coast shore seaside wave", "The beach, and the waves rolling in."),
    thing(Place::Snow, Stage::With(&objects::SLED), "sledding sled sledge sledged", "One more run on the sled."),
    thing(Place::Snow, Stage::With(&objects::SNOWMAN), "snowman", "Your snowman, hat and all."),
    thing(Place::Snow, Stage::With(&objects::SKIS), "skiing ski skied", "Your skis, and fresh snow."),
    thing(Place::Snow, Stage::Land, "snow snowing snowy snowed snowboarding snowboard", "Fresh snow, no footprints yet."),
    thing(Place::Lake, Stage::With(&objects::KAYAK), "kayak kayaking kayaked", "Your kayak, out on the lake."),
    thing(Place::Lake, Stage::With(&objects::BOAT), "boat rowing rowed rowboat", "Your boat, out on the lake."),
    thing(Place::Lake, Stage::With(&objects::BACKPACK), "hiking hike hiked backpack backpacking", "Pack down, boots off."),
    thing(Place::Forest, Stage::With(&objects::TENT), "camping camped tent campfire", "Tent up, fire going."),
    thing(Place::Meadow, Stage::With(&objects::PICNIC), "picnic picnicking", "The picnic is ready."),
    thing(Place::Meadow, Stage::With(&objects::HAY), "hay farm farming farmer", "Fresh hay in the field."),
    thing(Place::Lake, Stage::Land, "lake", "Down by the lake."),
    thing(Place::Lake, Stage::Land, "mountain alps climbing climbed climb summit", "Your mountains, up close."),
    thing(Place::Meadow, Stage::Land, "meadow butterfly bee", "Out in the meadow."),
    thing(Place::Desert, Stage::Land, "desert dune sahara canyon cactus camel", "Your desert, all the way to the rocks."),
    thing(Place::City, Stage::Land, "city downtown skyline concert nightlife", "Your city, from across the water."),
    thing(Place::Forest, Stage::Land, "forest woods mushroom deer fox", "Deep in the woods."),
];

/// After these, "your garden, in full bloom" could be cruel.
const NOT: &[&str] = &[
    "no", "not", "never", "without", "lost", "lose", "losing", "miss", "missed", "missing", "died", "dead", "dying", "broke", "broken",
    "cancelled", "canceled", "cant", "couldnt", "didnt", "dont", "wont", "ruined", "hate", "hated", "hurt", "accident", "drowned", "fire",
    "used", "wish", "stuck", "sick", "fell", "stitches", "injured", "hospital", "funeral", "grave", "cancer", "divorce", "destroyed", "gone", "grieving", "grief",
    "overwhelmed", "heartbroken", "scared", "stole", "stolen",
];

/// The time of day that somebody has written about.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum When {
    #[default]
    Unsaid,
    Night,
    /// While the sun is low.
    Low,
    Day,
}

pub fn when(words: &[String]) -> When {
    let has = |known: &str| known.split(' ').any(|known| words.iter().any(|word| is_same(word, known)));
    if has("night tonight midnight moonlight moon star stargazing starry") {
        When::Night
    } else if has("sunset sunrise dawn dusk evening twilight") {
        When::Low
    } else if has("noon midday daylight sunny sunshine") {
        When::Day
    } else {
        When::Unsaid
    }
}

/// Also if it is more than one of them.
pub fn is_same(word: &str, known: &str) -> bool {
    word.strip_prefix(known).is_some_and(|rest| matches!(rest, "" | "s" | "es"))
}

/// Which of `THINGS` somebody has written about, if it is a good thing.
pub fn find(words: &[String]) -> Option<usize> {
    if words.iter().any(|word| NOT.contains(&word.as_str())) {
        return None;
    }
    let has = |thing: &Thing| thing.words.split(' ').any(|known| words.iter().any(|word| is_same(word, known)));
    THINGS.iter().position(has)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_was_meant() {
        let says = |text: &str| {
            let words: Vec<String> = text.split(' ').map(str::to_owned).collect();
            find(&words).map(|thing| THINGS[thing].says)
        };
        assert_eq!(says("i planted flowers in the garden and i feel great"), Some("Your garden, in full bloom."));
        assert_eq!(says("took the kids sledding in the snow"), Some("One more run on the sled."));
        assert_eq!(says("we went camping by the lake"), Some("Tent up, fire going."));
        assert_eq!(says("my garden died"), None);
        let time = |text: &str| when(&text.split(' ').map(str::to_owned).collect::<Vec<_>>());
        assert_eq!(time("my garden at night"), When::Night);
        assert_eq!(time("a picnic at sunset"), When::Low);
        assert_eq!(time("my garden"), When::Unsaid);
        assert_eq!(says("i miss the sea"), None);
        assert_eq!(says("long day at work"), None);
    }

    #[test]
    fn they_are_short() {
        for thing in THINGS {
            assert!(thing.says.len() <= 42 && thing.says.ends_with('.'), "{}", thing.says);
        }
    }
}
