//! Avatars show no humans, neither real nor made up. Who asks for one gets an animal with the same
//! curls and glasses offered. Roles such as a wizard are simply played by an animal.
//!
//! Words alone don't tell, so the finished picture is looked at as well, see the `imagine` crate.

/// The one switch for this rule.
pub const HUMANS: bool = false;

const ANIMALS: [&str; 8] = ["fox", "cat", "bear", "rabbit", "raccoon", "panda", "penguin", "badger"];

const HUMAN: &str = "man woman men women boy girl person people human guy gal lady gentleman kid \
    child children toddler baby babies infant teenager teen adult dad daddy father mom mum mommy \
    mother grandma grandpa grandmother grandfather granny uncle aunt brother sister son daughter \
    wife husband girlfriend boyfriend bride groom dude bloke lad selfie myself celebrity actor \
    actress model influencer \
    mann frau mädchen kind baby mensch homme femme fille garçon enfant hombre mujer niña niño \
    persona uomo donna ragazza ragazzo bambino homem mulher menina menino kobieta mężczyzna \
    мужчина женщина девочка мальчик девушка парень человек";
/// In languages that leave no space between words.
const DENSE: [&str; 18] = [
    "男人", "女人", "男孩", "女孩", "男の子", "女の子", "男性", "女性", "人間", "人类", "人類",
    "美女", "帅哥", "赤ちゃん", "남자", "여자", "소년", "소녀",
];

const ROLE: &str = "wizard witch sorcerer warlock mage magician astronaut cosmonaut spaceman pirate \
    knight king queen prince princess emperor empress samurai ninja viking warrior soldier \
    gladiator cowboy cowgirl sheriff detective spy chef cook baker doctor nurse surgeon dentist \
    scientist professor teacher student wizardess firefighter fireman policeman policewoman cop \
    officer pilot sailor captain diver farmer gardener painter artist musician singer guitarist \
    drummer dj dancer ballerina clown jester monk nun priest pope angel cupid fairy elf mermaid \
    merman vampire dracula santa hunter archer assassin thief burglar judge lawyer builder \
    plumber mechanic engineer programmer hacker gamer writer poet reader librarian analyst \
    athlete footballer boxer wrestler surfer skater skier golfer climber runner cyclist racer \
    superhero superheroine hero heroine villain goddess god hippie punk barista waiter waitress \
    butler maid explorer archaeologist adventurer traveller traveler tourist hiker nomad \
    bodybuilder yogi shaman druid geisha pharaoh caveman cavewoman";

/// Who can play a role. An animal with one is no human already.
const CREATURE: &str = "fox cat kitten dog puppy bear rabbit bunny hare raccoon panda penguin badger \
    owl bird parrot eagle hawk duck goose swan chicken hen rooster chick sparrow sanderling crow \
    raven pigeon flamingo peacock turkey toucan puffin lion tiger leopard cheetah panther wolf \
    hyena jackal monkey ape gorilla chimp chimpanzee orangutan lemur sloth koala kangaroo otter \
    beaver squirrel chipmunk hedgehog mouse rat hamster mole bat skunk weasel ferret elk moose \
    deer reindeer goat sheep lamb ram cow bull ox bison buffalo yak horse pony donkey zebra \
    giraffe camel llama alpaca pig boar elephant mammoth rhino hippo walrus seal whale dolphin \
    orca shark fish goldfish octopus squid crab lobster shrimp snail slug frog toad newt gecko \
    lizard iguana chameleon snake turtle tortoise crocodile alligator dinosaur rex raptor dragon \
    unicorn griffin phoenix yeti troll goblin orc ogre gnome monster alien robot android ghost \
    zombie skeleton mummy slime blob mushroom cactus tree flower bee bumblebee wasp ant beetle \
    ladybug butterfly moth spider dragonfly grasshopper pumpkin potato tomato avocado banana \
    pineapple carrot egg cloud star moon sun rock stone cup teapot toaster snowman scarecrow \
    teddy toy puppet doll statue jellyfish axolotl capybara corgi poodle pug dachshund husky";

/// After these a word stands for itself: in "a pirate ship" and "a baby shoe" it doesn't.
const AFTER: &str = "with without in on at of from to for under over by near behind inside beside who \
    that and or as like is has wearing holding face head body being portrait mit und auf con avec";

/// "a snow man" is none.
const MADE: &str = "snow gingerbread stick sand straw paper tin clay bread wicker balloon";

fn is_in(list: &str, word: &str) -> bool {
    list.split_whitespace().any(|w| w == word)
}

/// The word, or the one that this is the plural of.
fn knows(list: &str, word: &str) -> bool {
    is_in(list, word)
        || word.strip_suffix('s').is_some_and(|w| is_in(list, w))
        || word.strip_suffix("es").is_some_and(|w| is_in(list, w))
}

struct Word {
    from: usize,
    to: usize,
    text: String,
}

fn split(wish: &str) -> Vec<Word> {
    let mut words: Vec<Word> = Vec::new();
    for (at, c) in wish.char_indices().filter(|(_, c)| c.is_alphanumeric()) {
        let end = at + c.len_utf8();
        match words.last_mut() {
            Some(word) if word.to == at => {
                word.to = end;
                word.text.extend(c.to_lowercase());
            }
            _ => words.push(Word { from: at, to: end, text: c.to_lowercase().collect() }),
        }
    }
    words
}

/// Whether the wish names an animal, a robot or the like, so that a figure of it is hardly a human.
pub fn names_creature(wish: &str) -> bool {
    split(wish).iter().any(|word| knows(CREATURE, &word.text))
}

/// The wish with animals in place of humans and in all roles, and whether there was a human.
pub(crate) fn animals(wish: &str) -> (String, bool) {
    let words = split(wish);
    let sum = wish.bytes().fold(7usize, |a, b| a.wrapping_mul(31).wrapping_add(b as usize));
    let animal = ANIMALS[sum % ANIMALS.len()];
    if DENSE.iter().any(|word| wish.contains(word)) {
        return (format!("a {animal}"), true);
    }
    let mut out = String::new();
    let mut done = 0;
    let mut is_human = false;
    let mut has_creature = false;
    for (i, word) in words.iter().enumerate() {
        let before = i.checked_sub(1).map(|i| &words[i]);
        let after = words.get(i + 1);
        let stands = after.is_none_or(|next| {
            let gap = &wish[word.to..next.from];
            // "a man's hat" is a hat.
            !gap.contains(['\'', '’', '-'])
                && (!gap.trim().is_empty()
                    || is_in(AFTER, &next.text)
                    || next.text.ends_with("ing")
                    || next.text.ends_with("ed"))
        });
        let me = word.text == "me" && before.is_none_or(|w| w.text == "of");
        let human = me
            || (stands
                && knows(HUMAN, &word.text)
                && !before.is_some_and(|w| is_in(MADE, &w.text)));
        let role = stands && !has_creature && knows(ROLE, &word.text);
        has_creature |= knows(CREATURE, &word.text);
        if !human && !role {
            continue;
        }
        is_human |= human;
        has_creature = true;
        let mut from = word.from;
        let mut article = "";
        if let Some(an) = before.filter(|w| w.text == "an") {
            // The animals all begin with other letters than "an" is for.
            article = if wish[an.from..].starts_with('A') { "A " } else { "a " };
            from = an.from;
        } else if me {
            article = "a ";
        }
        out.push_str(&wish[done..from]);
        out.push_str(article);
        out.push_str(animal);
        if role && !human {
            out.push(' ');
            done = word.from;
        } else {
            let many = ["men", "women", "people", "children", "babies"];
            let plural = word.text.ends_with('s') && !is_in(HUMAN, &word.text);
            if plural || many.contains(&word.text.as_str()) {
                out.push_str(if animal == "fox" { "es" } else { "s" });
            }
            done = word.to;
        }
    }
    out.push_str(&wish[done..]);
    (out, is_human)
}
