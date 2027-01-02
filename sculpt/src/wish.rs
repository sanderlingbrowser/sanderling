//! From a person's words to a figure: "a blue cat with a red scarf and glasses".
//!
//! Known things are put together from parts that fit each other, because every head has its eyes,
//! ears and neck in the same places. Words that mean nothing here are given back, so that the
//! browser can say what it left out instead of pretending.

use std::fmt::Write;

use crate::scene::Act;

pub struct Wish {
    /// For [`crate::Scene::parse`], together with [`crate::MOVES`].
    pub scene: String,
    /// What the figure likes to do.
    pub act: Act,
    /// Words that could not be drawn.
    pub missed: Vec<String>,
}

enum Ears {
    Pointed(f32),
    Round(f32),
    Long,
    Hanging,
    None,
}

enum Tail {
    Bushy,
    Thin,
    Stub,
    Tuft,
    None,
}

struct Beast {
    names: &'static str,
    main: &'static str,
    shade: &'static str,
    belly: &'static str,
    paws: &'static str,
    tips: &'static str,
    iris: &'static str,
    nose: &'static str,
    fur: f32,
    ears: Ears,
    /// How far the muzzle stands out, how thick it is, and whether it is as light as the belly.
    muzzle: (f32, f32, bool),
    tail: Tail,
    head: &'static str,
    body: &'static str,
}

const PLAIN: Beast = Beast {
    names: "",
    main: "#8d6a4c",
    shade: "#6b4c34",
    belly: "#f3e4cf",
    paws: "#8d6a4c",
    tips: "#8d6a4c",
    iris: "#6b4220",
    nose: "#17100f",
    fur: 0.045,
    ears: Ears::Round(0.11),
    muzzle: (0.38, 0.1, true),
    tail: Tail::Stub,
    head: "",
    body: "",
};

const CHEEKS: &str = "paint .17 .845 .22 size .18 .105 .24 turn 0 0 -14 color light soft .025 mirror
paint .1 1.1 .29 size .035 .018 .06 turn 0 0 18 color light soft .012 mirror
";
const STRIPES: &str = "paint 0 1.16 .2 to 0 1.3 .05 size .02 .012 color mark soft .008
paint .06 1.17 .2 to .1 1.28 .05 size .018 .01 color mark soft .008 mirror
paint .24 .98 .2 to .36 1.02 .1 size .016 .02 color mark soft .008 mirror
paint .24 .89 .2 to .36 .9 .1 size .014 .02 color mark soft .008 mirror
paint .3 1.1 .1 to .24 1.16 .15 size .016 .008 color mark soft .008 mirror
";
const BODY_STRIPES: &str = "paint .15 .62 .1 to .2 .6 -.1 size .016 .02 color mark soft .008 mirror
paint .17 .5 .12 to .26 .47 -.1 size .014 .022 color mark soft .008 mirror
paint .2 .36 .1 to .28 .34 -.1 size .014 .022 color mark soft .008 mirror
paint .27 .24 .12 to .29 .22 -.08 size .014 .02 color mark soft .008 mirror
";

const BEASTS: &[Beast] = &[
    Beast {
        names: "fox",
        main: "#d9621e", shade: "#b04208", belly: "#fff1de", paws: "#33211c", tips: "#33211c",
        iris: "#b8651a", fur: 0.05, ears: Ears::Pointed(0.32), muzzle: (0.43, 0.058, true),
        tail: Tail::Bushy, head: CHEEKS, ..PLAIN
    },
    Beast {
        names: "cat kitten kitty",
        main: "#e39a4a", shade: "#c0702a", belly: "#fff4e4", paws: "#fff4e4", tips: "#e39a4a",
        iris: "#5f9a3c", nose: "#d98380", fur: 0.035, ears: Ears::Pointed(0.2),
        muzzle: (0.33, 0.075, true), tail: Tail::Thin, head: STRIPES, body: BODY_STRIPES, ..PLAIN
    },
    Beast {
        names: "dog puppy doggy hound retriever labrador",
        main: "#c98f4e", shade: "#a8702f", belly: "#f6e3c4", paws: "#f6e3c4", tips: "#8c5526",
        fur: 0.045, ears: Ears::Hanging, muzzle: (0.42, 0.09, true), tail: Tail::Thin, ..PLAIN
    },
    Beast { names: "bear teddy grizzly", ..PLAIN },
    Beast {
        names: "panda",
        main: "#f6f2ea", shade: "#e2dccf", belly: "#f6f2ea", paws: "#1d1b1e", tips: "#1d1b1e",
        iris: "#4a2c18",
        head: "paint .15 .975 .28 size .115 .125 .12 turn 0 0 24 color mark soft .015 mirror\n",
        body: "paint 0 .66 0 size .3 .1 .3 color mark soft .03\n", ..PLAIN
    },
    Beast {
        names: "polar polarbear",
        main: "#f5f4f0", shade: "#dfe3e6", belly: "#ffffff", paws: "#f5f4f0", tips: "#e5e3de", ..PLAIN
    },
    Beast {
        names: "tiger",
        main: "#e8832a", shade: "#c9641a", belly: "#fff6e8", paws: "#e8832a", tips: "#1f1715",
        iris: "#c9a227", nose: "#c97a72", fur: 0.035, ears: Ears::Round(0.09), muzzle: (0.38, 0.1, true),
        tail: Tail::Thin, head: STRIPES, body: BODY_STRIPES, ..PLAIN
    },
    Beast {
        names: "lion",
        main: "#d9a552", shade: "#b9822f", belly: "#f7e6c6", paws: "#d9a552", tips: "#c48a3a",
        iris: "#b07a1c", nose: "#8a4b40", fur: 0.035, ears: Ears::Round(0.085), tail: Tail::Tuft,
        head: "ball 0 .98 -.04 size .4 .38 .17 color mane blend .04\nball 0 .76 .06 size .24 .16 .17 color mane blend .05\n",
        ..PLAIN
    },
    Beast {
        names: "wolf husky",
        main: "#7d838c", shade: "#4f555e", belly: "#eef0f2", paws: "#eef0f2", tips: "#3d4148",
        iris: "#5aa0c8", fur: 0.055, ears: Ears::Pointed(0.25), muzzle: (0.45, 0.07, true),
        tail: Tail::Bushy, head: CHEEKS, ..PLAIN
    },
    Beast {
        names: "raccoon racoon",
        main: "#83817f", shade: "#5c5a59", belly: "#d9d6d2", paws: "#2b2829", tips: "#d9d6d2",
        fur: 0.05, ears: Ears::Round(0.08), muzzle: (0.42, 0.06, true), tail: Tail::Bushy,
        head: "paint .17 .97 .27 size .15 .085 .12 turn 0 0 -14 color mark soft .02 mirror\npaint .14 1.09 .28 size .12 .025 .1 turn 0 0 -10 color light soft .015 mirror\n", ..PLAIN
    },
    Beast {
        names: "rabbit bunny hare",
        main: "#b79f88", shade: "#98806a", belly: "#fbf3e8", paws: "#fbf3e8", tips: "#b79f88",
        nose: "#d98f8c", fur: 0.045, ears: Ears::Long, muzzle: (0.33, 0.08, true), ..PLAIN
    },
    Beast {
        names: "mouse rat hamster",
        main: "#a49a94", shade: "#857b76", belly: "#f4ece6", paws: "#e0a9a0", tips: "#a49a94",
        nose: "#d98f8c", fur: 0.03, ears: Ears::Round(0.17), muzzle: (0.42, 0.045, false),
        tail: Tail::Thin, ..PLAIN
    },
    Beast {
        names: "koala",
        main: "#949ba3", shade: "#767d86", belly: "#eceef0", paws: "#949ba3", tips: "#dfe3e6",
        fur: 0.05, ears: Ears::Round(0.16), muzzle: (0.3, 0.09, false), tail: Tail::None,
        head: "ball 0 .92 .34 size .065 .1 .05 color snout blend .01\n", ..PLAIN
    },
    Beast {
        names: "pig piglet",
        main: "#f0a7a0", shade: "#e08d88", belly: "#f7c4bc", paws: "#c9776f", tips: "#f0a7a0",
        nose: "#e58c86", fur: 0.012, ears: Ears::Pointed(0.13), muzzle: (0.36, 0.085, false),
        head: "ball 0 .875 .44 size .09 .072 .03 color snout blend .01\n", ..PLAIN
    },
    Beast {
        names: "cow",
        main: "#f4efe8", shade: "#e2dbd0", belly: "#f0b9ab", paws: "#3b2f2c", tips: "#3b2f2c",
        nose: "#c98d80", fur: 0.022, ears: Ears::Hanging, muzzle: (0.38, 0.125, true), tail: Tail::Tuft,
        head: "limb .12 1.24 .02 to .22 1.38 .03 size .04 .018 color horn blend .015 mirror\npaint .2 1.08 .2 size .15 .16 .2 color mark soft .012\n",
        body: "paint -.2 .5 .05 size .14 .16 .2 color mark soft .012\npaint .22 .25 0 size .12 .12 .2 color mark soft .012\n", ..PLAIN
    },
    Beast {
        names: "monkey ape chimp gorilla",
        main: "#5f4030", shade: "#452c20", belly: "#dcb08a", paws: "#dcb08a", tips: "#dcb08a",
        fur: 0.045, ears: Ears::Round(0.11), muzzle: (0.34, 0.12, true), tail: Tail::Thin,
        head: "paint .1 1.0 .3 size .15 .15 .12 color light soft .015 mirror\n", ..PLAIN
    },
    Beast {
        names: "dragon dinosaur dino lizard",
        main: "#4d9a4a", shade: "#2f7036", belly: "#e9d98c", paws: "#4d9a4a", tips: "#2f7036",
        iris: "#d9a520", nose: "#2f7036", fur: 0.0, ears: Ears::None, muzzle: (0.42, 0.11, false),
        tail: Tail::Thin,
        head: "limb .14 1.22 -.02 to .24 1.44 -.14 size .05 .012 color horn blend .02 mirror\nlimb .3 1.0 0 to .47 1.06 -.06 size .05 .01 color main blend .04 mirror\nlimb 0 1.25 .1 to 0 1.36 .05 size .045 .008 color mark blend .02\nlimb 0 1.24 -.08 to 0 1.35 -.16 size .05 .008 color mark blend .02\n",
        body: "limb .1 .6 -.16 to .5 .92 -.3 size .035 .016 color main blend .04 mirror\nlimb .5 .92 -.3 to .66 .62 -.3 size .016 .008 color main blend .02 mirror\nlimb .49 .9 -.3 to .46 .52 -.28 size .016 .008 color main blend .02 mirror\nbox .4 .68 -.28 size .17 .13 .006 turn 0 14 -32 color mark blend .02 mirror\n", ..PLAIN
    },
    Beast {
        names: "unicorn horse pony",
        main: "#f7f3f6", shade: "#e6dfe8", belly: "#ffffff", paws: "#c9a6d8", tips: "#f7f3f6",
        iris: "#7a5bb0", nose: "#d9a0b4", fur: 0.02, ears: Ears::Pointed(0.13), muzzle: (0.42, 0.1, false),
        tail: Tail::Bushy,
        head: "limb 0 1.22 .18 to 0 1.56 .3 size .045 .006 color horn blend .008\nball 0 1.24 .0 size .09 .1 .2 color mane blend .03\nball .1 1.05 -.18 size .16 .3 .12 color mane blend .04\n", ..PLAIN
    },
];

/// Things to wear: names, the color they have without another wish, and the shapes. `worn` is the
/// color, `dark` and `metal` are always there.
const WORN: &[(&str, &str, &str)] = &[
    ("headphones headphone headset earphones", "#ff5a4f", "part phones on head loose at 0 1.0 .03
limb .36 1.0 .08 to .345 1.15 .1 size .017 color dark blend .004 mirror
limb .345 1.15 .1 to .26 1.26 .12 size .017 color dark blend .004 mirror
limb .26 1.26 .12 to .11 1.33 .125 size .019 .026 color dark blend .004 mirror
limb .11 1.33 .125 to 0 1.342 .125 size .03 color worn blend .004 mirror
ball .352 .95 .05 size .055 .125 .125 color pad mirror
ball .392 .95 .05 size .045 .11 .11 color dark blend .01 mirror
part rim on head loose at 0 1.0 .03
ring .422 .95 .05 size .075 .013 turn 0 0 90 color worn mirror
"),
    ("glasses spectacles nerd", "#2b2320", "part glasses on head loose at 0 1.0 .3
ring .135 .995 .385 size .105 .011 turn 90 14 0 color worn mirror
limb .035 1.01 .402 to 0 1.02 .41 size .01 color worn blend .005 mirror
limb .238 1.01 .36 to .345 1.03 .1 size .01 color worn mirror
"),
    ("sunglasses shades cool", "#101014", "part glasses on head loose at 0 1.0 .3
ball .135 .99 .375 size .115 .085 .022 turn 0 14 0 color glass mirror
ring .135 .99 .382 size .104 .012 turn 90 14 0 color worn blend .004 mirror
limb .035 1.02 .402 to 0 1.025 .41 size .012 color worn blend .005 mirror
limb .238 1.01 .36 to .345 1.03 .1 size .012 color worn mirror
"),
    ("scarf", "#c8322b", "part scarf on body loose at 0 .74 .03
ring 0 .735 .03 size .17 .058 turn 6 0 0 color wool
ring 0 .69 .035 size .175 .05 turn 10 0 6 color wool blend .02
limb .08 .68 .2 to .12 .43 .27 size .05 .058 color wool blend .03
move swing x 4 every 2.6
"),
    ("hat tophat cylinder gentleman", "#1c1a20", "part hat on head loose at 0 1.25 .05
ball 0 1.27 .04 size .24 .016 .24 turn -6 0 8 color worn
limb 0 1.32 .035 to -.03 1.5 .02 size .14 .15 color worn blend .01
paint -.005 1.33 .03 size .18 .035 .18 turn -6 0 8 color band soft .004
"),
    ("wizard witch magic magician", "#4b3a9e", "part hat on head loose at 0 1.25 .05
ball 0 1.26 .04 size .33 .018 .33 turn -6 0 4 color worn
limb 0 1.29 .03 to -.02 1.56 0 size .17 .07 color worn blend .03
limb -.02 1.56 0 to -.14 1.72 -.02 size .07 .012 color worn blend .04
paint 0 1.31 .03 size .22 .03 .22 turn -6 0 4 color band soft .004
"),
    ("beanie cap bobble winter", "#2f6fb5", "part hat on head loose at 0 1.2 .05
ball 0 1.17 .03 size .285 .185 .25 turn -8 0 0 color wool
ring 0 1.17 .04 size .25 .04 turn -6 0 0 color wool blend .01
ball 0 1.4 -.01 size .07 color puff
"),
    ("crown king queen prince princess royal", "#e0aa2a", "part crown on head loose at 0 1.26 .05
ring 0 1.27 .04 size .15 .022 turn -6 0 0 color metal
limb 0 1.28 .19 to 0 1.42 .2 size .03 .008 color metal blend .02
limb .11 1.28 .14 to .125 1.41 .15 size .03 .008 color metal blend .02 mirror
limb .15 1.27 .03 to .17 1.4 .03 size .03 .008 color metal blend .02 mirror
limb .1 1.27 -.08 to .12 1.4 -.09 size .03 .008 color metal blend .02 mirror
ball 0 1.28 .205 size .022 color worn blend .002
"),
    ("party birthday", "#e0559a", "part hat on head loose at 0 1.25 .05
limb 0 1.27 .05 to .04 1.58 .03 size .13 .012 color worn
ball .042 1.6 .03 size .045 color puff
"),
    ("bowtie bow tie", "#c8322b", "part bow on body loose at 0 .71 .2
limb .02 .7 .215 to .12 .7 .215 size .02 .05 color worn mirror
ball 0 .7 .225 size .028 color worn blend .01
"),
    ("flower flowers", "#f2a7c3", "part flower on head loose at .2 1.2 .2
ball .2 1.2 .22 size .03 color metal
ball .25 1.21 .215 size .034 .026 .02 color worn blend .01
ball .215 1.25 .2 size .026 .034 .02 color worn blend .01
ball .17 1.24 .215 size .03 .03 .02 color worn blend .01
ball .155 1.19 .235 size .034 .026 .02 color worn blend .01
ball .195 1.15 .24 size .026 .034 .02 color worn blend .01
"),
];

/// Things: names, color, what burns (height of the middle and size), and the figure.
const THINGS: &[(&str, &str, f32, f32, &str)] = &[
    ("soccer football", "#f4f2ec", 0.55, 0.46, "color leather MAIN panels #17181c gloss .35
part body at 0 .55 0
move rest bob y .03 every 1.7
part ball on body at 0 .55 0
move spin y every 7
move rest swing x 14 every 5
ball 0 .55 0 size .46 color leather
"),
    ("planet saturn space", "#d9a867", 0.8, 0.42, "color rock MAIN speckles #a8703c .8 gloss .1
color ice #e9dcc4 speckles #a89878 .7
part body at 0 .8 0
move rest bob y .03 every 4
part ball on body at 0 .8 0
move spin y every 14
ball 0 .8 0 size .42 color rock
part halo on body loose at 0 .8 0
move swing z 3 every 6
ring 0 .8 0 size .64 .02 turn 16 0 14 color ice
ring 0 .8 0 size .7 .03 turn 16 0 14 color ice blend .03
"),
    ("mushroom toadstool", "#c9302c", 0.6, 0.4, "color cap MAIN gloss .45
color stem #f5ead6
color dot #fffaf0
part body at 0 0 0
move breathe .012 every 3
limb 0 .1 0 to 0 .6 0 size .17 .12 color stem
part cap on body loose at 0 .6 0
move rest swing z 3 every 4
ball 0 .74 0 size .48 .3 .48 color cap
cut 0 .5 0 size .44 .16 .44 color stem blend .04
paint .1 .96 .28 size .085 .085 .1 color dot soft .006
paint -.2 .88 .3 size .07 .07 .1 color dot soft .006
paint .33 .8 .22 size .06 .07 .1 color dot soft .006
paint -.05 .74 .46 size .065 .06 .1 color dot soft .006
paint -.38 .74 .18 size .06 .07 .1 color dot soft .006
paint -.05 1.02 0 size .09 .06 .09 color dot soft .006
paint .2 .7 .42 size .04 .04 .1 color dot soft .006
"),
    ("cactus", "#4f9a55", 0.7, 0.34, "color green MAIN speckles #2f6e3a .4 fur .018
color pot #c96f45
color soil #3a2a22
color bloom #ec6fa4
part body at 0 .3 0
move rest swing z 2.5 every 3
limb 0 .35 0 to 0 1.05 0 size .2 .18 color green
limb .17 .62 0 to .36 .66 0 size .08 color green blend .04
limb .36 .66 0 to .37 .88 0 size .08 .075 color green blend .03
limb -.17 .76 0 to -.34 .8 0 size .075 color green blend .04
limb -.34 .8 0 to -.35 .97 0 size .075 .07 color green blend .03
part bloom on body loose at 0 1.22 0
ball .05 1.25 .02 size .05 .04 .05 color bloom mirror
ball 0 1.27 .05 size .045 color bloom blend .02
ball 0 1.26 -.04 size .045 color bloom blend .02
part pot at 0 0 0 loose
limb 0 .14 0 to 0 .26 0 size .22 .27 color pot
cut 0 .5 0 size .25 .15 .25 color soil blend .01
cut 0 -.1 0 size .5 .1 .5 color pot
ring 0 .36 0 size .25 .035 color pot blend .01
"),
    ("coffee tea mug cup cocoa", "#e8e2d8", 0.5, 0.42, "color cup MAIN gloss .6
color drink #4a2814 gloss .7
part body at 0 0 0
move rest swing z 1.5 every 4
limb 0 .26 0 to 0 .6 0 size .28 .32 color cup
cut 0 .86 0 size .6 .2 .6 blend .02
cut 0 .72 0 size .28 .14 .28 color drink blend .01
cut 0 -.04 0 size .6 .08 .6 blend .03
ring .34 .42 0 size .14 .042 turn 90 0 0 color cup blend .03
"),
];

const COLORS: &[(&str, &str, &str)] = &[
    ("red crimson", "#c8322b", "#9a1f1c"),
    ("orange", "#e8832a", "#bd5f14"),
    ("yellow golden gold", "#edc040", "#c99a22"),
    ("green", "#4d9a4a", "#2f7036"),
    ("teal turquoise", "#2a9a94", "#177069"),
    ("blue", "#3f74cf", "#27509e"),
    ("purple violet", "#7f52c4", "#5b3596"),
    ("pink", "#ef8fb4", "#d76c97"),
    ("brown", "#8a5a38", "#673f24"),
    ("black dark", "#26242a", "#17161a"),
    ("white", "#f6f3ee", "#dfdad2"),
    ("grey gray silver", "#8f949b", "#6c7178"),
];

/// The code for a color word, or a quiet grey.
pub(crate) fn color_named(name: &str) -> &'static str {
    COLORS.iter().find(|c| has(c.0, name)).map_or("#9a948c", |c| c.1)
}

const SMALL_WORDS: &str = "a an the with and wearing wears who is that has having in on his her its their my of me please icon 3d cute little small tiny sweet nice draw make show want i it for to some very animal ball pair looking like friendly funny adorable baby big";

fn has(names: &str, word: &str) -> bool {
    names.split(' ').any(|n| n == word || (word.strip_suffix('s') == Some(n) && n.len() > 2))
}

/// Reads the words. None if nothing in them is known.
pub fn wish(text: &str) -> Option<Wish> {
    let mut beast = None;
    let mut thing = None;
    let mut worn: Vec<(usize, Option<usize>)> = Vec::new();
    let mut color = None;
    let mut own = None;
    let mut act = Act::Rest;
    let mut fire = false;
    let mut missed = Vec::new();
    let lower = text.chars().take(300).collect::<String>().to_lowercase();
    for word in lower.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()) {
        if let Some(at) = COLORS.iter().position(|c| has(c.0, word)) {
            color = Some(at);
        } else if let Some(at) = BEASTS.iter().position(|b| has(b.names, word)) {
            if beast.is_none() && thing.is_none() {
                beast = Some(at);
                own = color.take();
            } else if !(word == "bear" || BEASTS[at].names.starts_with("bear")) {
                missed.push(word.to_string());
            }
        } else if let Some(at) = WORN.iter().position(|w| has(w.0, word)) {
            // "wizard hat" and "birthday party" are one thing.
            let same = |a: usize| WORN[a].2.split('\n').next() == WORN[at].2.split('\n').next();
            if !worn.iter().any(|w| same(w.0)) {
                worn.push((at, color.take()));
            }
        } else if let Some(at) = THINGS.iter().position(|t| has(t.0, word)) {
            if beast.is_none() && thing.is_none() {
                thing = Some(at);
                own = color.take();
            } else {
                missed.push(word.to_string());
            }
        } else if has("fire burning flame flaming blazing burn", word) {
            fire = true;
        } else if has("sleepy sleeping tired asleep napping nap", word) {
            act = Act::Nap;
        } else if has("happy jumping excited cheering dancing joyful", word) {
            act = Act::Cheer;
        } else if has("curious looking watching", word) {
            act = Act::Look;
        } else if !has(SMALL_WORDS, word) {
            missed.push(word.to_string());
        }
    }
    let mut out = String::from("light .8 1.3 1\ncolor floor #cfc8be\nground floor 1.5\n");
    let (mut middle, mut size) = (0.55, 0.42);
    if let Some(at) = beast {
        beast_scene(&mut out, &BEASTS[at], own, &worn);
    } else if let Some(at) = thing {
        let (_, main, m, s, figure) = &THINGS[at];
        (middle, size) = (*m, *s);
        out.push_str("camera 1 1.5 4.4 to 0 .66 0 lens 25\n");
        out.push_str(&figure.replace("MAIN", own.map_or(main, |c| COLORS[c].1)));
        missed.extend(worn.iter().map(|w| WORN[w.0].0.split(' ').next().unwrap().to_string()));
    } else {
        return None;
    }
    if fire {
        // On the first part, which everything else hangs on.
        let _ = writeln!(out, "part flames on body at 0 0 0\nfire 0 {middle} 0 size {size} high 3.1");
    }
    Some(Wish { scene: out, act, missed })
}

fn beast_scene(out: &mut String, b: &Beast, own: Option<usize>, worn: &[(usize, Option<usize>)]) {
    let (main, shade) = own.map_or((b.main, b.shade), |c| (COLORS[c].1, COLORS[c].2));
    // What had the color of the body keeps it.
    let like = |c: &'static str| if c == b.main { main } else { c };
    let fur = |share: f32| match b.fur * share {
        f if f >= 0.004 => format!("fur {f:.3}"),
        _ => "gloss .25".to_string(),
    };
    let (long, short) = (fur(1.0), fur(0.65));
    let _ = write!(
        out,
        "camera 1.35 1.25 4.3 to 0 .8 0 lens 24
color main {main} speckles {shade} .3 {long}
color face {main} speckles {shade} .3 {short}
color belly {belly} {long}
color light {belly} {short}
color muzzle {muzzle} {tiny}
color paws {paws} {half}
color tips {tips} {half}
color mark {mark} {short}
color mane {mane} speckles {mane2} .5 fur .085
color inner #c97f6e {tiny}
color snout {nose} gloss .35
color nose {nose} gloss .8
color mouth #4a211b
color horn #e9dcc0 gloss .4
color white #fffdf8 gloss .9
color iris {iris} gloss 1
color pupil #0c0706 gloss 1
part body at 0 .12 0 hair 0 1.0 .05
ball 0 .34 -.04 size .25 .3 .24 color main
ball 0 .56 0 size .18 .2 .17 color main blend .12
ball .17 .2 .03 size .115 .17 .2 turn -12 14 0 color main blend .06 mirror
limb .18 .05 .1 to .2 .045 .25 size .055 color paws blend .04 mirror
limb .085 .46 .12 to .085 .07 .2 size .075 .05 color main blend .05 mirror
ball .085 .05 .235 size .062 .048 .08 color paws blend .03 mirror
paint .085 .07 .2 size .09 .1 .12 color paws soft .04 mirror
paint 0 .54 .2 size .14 .2 .14 color belly soft .03
{body}",
        belly = b.belly,
        muzzle = if b.muzzle.2 { b.belly } else { main },
        tiny = fur(0.35),
        half = fur(0.5),
        paws = like(b.paws),
        tips = like(b.tips),
        mark = match b.names.split(' ').next() {
            Some("cat" | "dragon") => shade,
            _ => "#1f1a1c",
        },
        mane = if b.names.starts_with("lion") { "#8a4a1e" } else { "#c58ae0" },
        mane2 = if b.names.starts_with("lion") { "#5f2e10" } else { "#7fc4ee" },
        nose = b.nose,
        iris = b.iris,
        body = b.body,
    );
    let tail = "part tail on body at 0 .12 -.2\nmove swing y 9 every 2.2\nmove cheer swing y 20 every .4\n";
    match b.tail {
        Tail::Bushy => {
            let (color, tip) =
                if b.names.starts_with("unicorn") { ("mane", "mane") } else { ("main", "belly") };
            let _ = write!(out, "{tail}limb 0 .12 -.2 to -.28 .15 -.26 size .07 .12 color {color} blend .1
limb -.28 .15 -.26 to -.48 .3 -.14 size .125 .15 color {color} blend .08
limb -.48 .3 -.14 to -.54 .6 -.06 size .14 .04 color {color} blend .08
paint -.55 .6 -.05 size .18 .17 .18 color {tip} soft .03\n");
            if b.names.starts_with("raccoon") {
                out.push_str("paint -.25 .15 -.25 size .05 .3 .3 color mark soft .01\npaint -.4 .24 -.2 size .05 .3 .3 color mark soft .01 turn 0 0 30\n");
            }
        },
        Tail::Thin | Tail::Tuft => {
            let _ = write!(out, "{tail}limb 0 .1 -.2 to -.3 .1 -.24 size .055 .05 color main blend .06
limb -.3 .1 -.24 to -.46 .24 -.16 size .05 .045 color main blend .04
limb -.46 .24 -.16 to -.5 .46 -.1 size .045 .03 color main blend .04
paint -.5 .48 -.1 size .08 .09 .09 color tips soft .02\n");
            if matches!(b.tail, Tail::Tuft) {
                out.push_str("ball -.5 .5 -.1 size .06 .09 .06 color tips blend .03\n");
            }
        },
        Tail::Stub => {
            let _ = writeln!(out, "{tail}ball 0 .2 -.3 size .08 color main blend .04");
        },
        Tail::None => {},
    }
    let (front, thick, _) = b.muzzle;
    let _ = write!(
        out,
        "part head on body at 0 .7 .03 hair 0 .9 .5
move rest swing z 4 every 2.9
ball 0 .98 .05 size .33 .28 .27 color face blend .08
ball .18 .88 .1 size .165 .13 .15 color face blend .08 mirror
limb 0 .885 .2 to 0 .865 {front} size .12 {thick} color face blend .09
cut .135 .995 .375 size .085 .09 .07 color face blend .05 mirror
paint 0 {low} {at} size {wide} {tall} .2 color muzzle soft .02
{head}part nose on head loose at 0 .9 .45\n",
        at = front - 0.06,
        low = 0.865 - thick * 0.35,
        wide = thick * 1.25 + 0.02,
        tall = thick * 0.95 + 0.01,
        head = b.head,
    );
    let tip = front + thick;
    if !b.head.contains("color snout") {
        let _ = writeln!(out, "ball 0 {} {} size .042 .032 .028 color nose", 0.875 + thick * 0.55, tip - thick * 0.16);
    } else if b.names.starts_with("pig") {
        out.push_str("ball .032 .88 .472 size .014 .022 .01 color mouth mirror\n");
    }
    if !b.names.starts_with("koala") {
        let m = 0.865 - thick * 0.3;
        let _ = write!(out, "limb 0 {m} {} to {} {} {} size .006 color mouth mirror
limb {} {} {} to {} {m} {} size .006 .004 color mouth mirror\n",
            tip - thick * 0.05, thick * 0.55, m - 0.016, tip - thick * 0.22,
            thick * 0.55, m - 0.016, tip - thick * 0.22, thick * 0.98, tip - thick * 0.75);
    }
    let ear = "move dip x -16 every 3.4 for .3\nmove nap hold x -20\n";
    match b.ears {
        Ears::Pointed(h) => {
            let (x, y) = (0.21 + h * 0.28, 1.14 + h);
            let w = 0.085 + h * 0.11;
            let _ = write!(out, "part ear on head mirror at .2 1.18 .03 hair .2 1.0 .03\n{ear}limb .21 1.14 0 to {x} {y} -.03 size {w} .018 color face blend .05
cut .225 1.18 {} to {} {} .02 size {} .012 color inner blend .02
paint {x} {y} -.03 size .08 {} .09 color tips soft .03\n",
                w * 0.72, x - 0.008, y - 0.05, w * 0.52, h * 0.28);
        },
        Ears::Round(r) => {
            let (x, y) = (0.23 + r * 0.3, 1.18 + r * 0.45);
            let _ = write!(out, "part ear on head mirror at .2 1.16 .03 hair .2 1.0 .03\n{ear}ball {x} {y} .0 size {r} {r} {} color tips blend .03
cut {x} {} {} size {} {} {} color inner blend .02\n",
                r * 0.5, y + r * 0.05, r * 0.5, r * 0.62, r * 0.62, r * 0.35);
        },
        Ears::Long => {
            let _ = write!(out, "part ear on head mirror at .12 1.2 .0 hair .1 1.0 0\n{ear}limb .11 1.16 -.02 to .17 1.42 -.04 size .07 .085 color face blend .04
limb .17 1.42 -.04 to .2 1.66 -.1 size .085 .03 color face blend .03
cut .125 1.24 .075 to .195 1.58 .0 size .04 .03 color inner blend .02\n");
        },
        Ears::Hanging => {
            let _ = write!(out, "part ear on head mirror at .24 1.14 .03 hair .2 1.3 .03\n{ear}limb .24 1.14 .02 to .37 1.06 .05 size .07 .085 color tips blend .03
limb .37 1.06 .05 to .4 .84 .08 size .085 .06 color tips blend .03\n");
        },
        Ears::None => {},
    }
    out.push_str("part eye on head loose mirror at .135 .995 .27
ball .135 .995 .27 size .078 .086 .06 turn -4 18 0 color white
paint .133 .995 .325 size .062 .07 .05 color iris soft .005
paint .131 .995 .33 size .041 .049 .05 color pupil soft .004
paint .152 1.022 .33 size .014 .015 .05 color white soft .003
paint .115 .972 .33 size .007 .007 .05 color white soft .003
color dark #2b2f3a gloss .7
color pad #15161b gloss .1
color glass #0d0f16 gloss 1
color metal #e0aa2a gloss .85
color band #e6c15a gloss .3
color puff #fbf7f0 fur .035\n");
    for (i, (at, color)) in worn.iter().enumerate() {
        let (_, usual, shapes) = WORN[*at];
        let (code, second) = color.map_or((usual, usual), |c| (COLORS[c].1, COLORS[c].2));
        let _ = writeln!(out, "color worn{i} {code} gloss .5\ncolor wool{i} {code} speckles {second} .6 fur .014");
        out.push_str(&shapes.replace("color worn", &format!("color worn{i}")).replace("color wool", &format!("color wool{i}")));
    }
}
