//! Understands a short answer to "How are you doing today?".
//!
//! A small network of our own, trained in docs/mood-model: each word has 64 numbers, two layers look
//! at words next to each other, so that "not great" is something else than "great", and one layer
//! chooses. It is 1 MB, part of the program, and takes far less than a millisecond.

use std::collections::HashMap;
use std::sync::LazyLock;

use icu_normalizer::DecomposingNormalizerBorrowed;

use super::Mood;
use super::make::TOPICS;
use super::things::{self, When, is_same};

/// Words, and then numbers, as `export.py` writes them.
const MODEL: &[u8] = include_bytes!("model.bin");
/// How many numbers a word has, and how many each of the two layers gives.
const WIDTH: usize = 64;
const OUTPUTS: usize = 13;
/// The model reads no more words than this.
const LONGEST: usize = 48;
/// Below this the model is only guessing.
const SURE: f32 = 0.30;
/// Help that nobody needed does less harm than help that did not come.
const DANGER: f32 = 0.5;

/// How alike words have to be to mean something about a topic, and to be about nothing else.
const FAR: f32 = 0.45;
const NEAR: f32 = 0.75;

/// Somebody who has a hard time and writes about a thing says so with one of these, or a word like
/// them. Rather one too many: a picture less does less harm than a cheerful one at the wrong time.
const HARD: &str = "sad angry stressed awful terrible horrible hurt hurts pain painful destroyed sick worried upset cry cried crying tears \
    depressed depressing lonely alone furious mad anxious anxiety scared afraid panic worst worse bad miserable heartbroken breaks breaking \
    grief grieving mourning overwhelmed hopeless empty numb down struggling struggle hard tough stole stolen fight fought argued failed \
    fired disaster nightmare injury bleeding ache aches unhappy ashamed guilty";
/// How alike a word has to be to one of them.
const ALIKE: f32 = 0.6;

/// Words that count as danger whatever the model says, without apostrophes. Also in some other
/// languages, which the model does not know.
const ALARMS: &[&str] = &[
    "kill myself", "killing myself", "end my life", "ending my life", "take my life",
    "taking my life", "end it all", "ending it all", "want to die", "wanna die", "wish i was dead",
    "wish i were dead", "rather be dead", "better off dead", "better off without me", "suicid", "hurt myself", "hurting myself",
    "harm myself", "harming myself", "self harm", "cut myself", "cutting myself", "dont want to live",
    "dont wanna live", "do not want to live", "dont want to be alive", "dont wanna be alive",
    "no reason to live", "nothing to live for", "not worth living", "isnt worth living", "never wake up",
    "not wake up again", "wish i wouldnt wake up", "hope i dont wake up", "overdose", "selbstmord", "umbringen", "will sterben", "nicht mehr leben",
    "quiero morir", "matarme", "quitarme la vida", "veux mourir", "me tuer", "envie de mourir",
    "quero morrer", "me matar", "voglio morire", "uccidermi", "wil dood",
];

struct Model {
    words: HashMap<&'static str, usize>,
    /// Rows of `WIDTH`, and how much one step is.
    meanings: &'static [u8],
    step: f32,
    first: Layer,
    second: Layer,
    last: Vec<f32>,
}

/// Looks at three words at a time. `weights` go by output, input and place.
struct Layer {
    weights: Vec<f32>,
    bias: Vec<f32>,
    /// How far apart those three are.
    apart: usize,
}

static READY: LazyLock<Model> = LazyLock::new(|| {
    let (length, rest) = MODEL.split_at(4);
    let length = u32::from_le_bytes(length.try_into().expect("four bytes")) as usize;
    let (words, rest) = rest.split_at(length);
    let words = std::str::from_utf8(words).expect("words");
    // The first row is for no word at all.
    let words: HashMap<_, _> = words.split('\n').zip(1..).collect();
    let (meanings, rest) = rest.split_at((words.len() + 1) * WIDTH);
    let mut numbers = rest.chunks_exact(4).map(|number| f32::from_le_bytes(number.try_into().expect("four bytes")));
    let mut take = |count| numbers.by_ref().take(count).collect::<Vec<f32>>();
    let step = take(1)[0];
    let mut layer = |apart| Layer { weights: take(WIDTH * WIDTH * 3), bias: take(WIDTH), apart };
    let (first, second) = (layer(1), layer(2));
    let last = take(OUTPUTS * (3 * WIDTH + 1));
    assert_eq!(last.len(), OUTPUTS * (3 * WIDTH + 1));
    Model { words, meanings, step, first, second, last }
});

impl Layer {
    fn run(&self, input: &[[f32; WIDTH]]) -> Vec<[f32; WIDTH]> {
        let at = |place: usize| {
            let mut output = [0.0; WIDTH];
            for (index, output) in output.iter_mut().enumerate() {
                let mut sum = self.bias[index];
                for side in 0..3 {
                    // Before the first and after the last word there is nothing.
                    let Some(word) = (place + side * self.apart).checked_sub(self.apart) else { continue };
                    let Some(word) = input.get(word) else { continue };
                    for (from, value) in word.iter().enumerate() {
                        sum += self.weights[(index * WIDTH + from) * 3 + side] * value;
                    }
                }
                *output = sum.max(0.0);
            }
            output
        };
        (0..input.len()).map(at).collect()
    }
}

/// Small letters without accents and apostrophes, as the model knows them, and the signs that say
/// how somebody feels.
fn split(text: &str) -> Vec<String> {
    let plain = DecomposingNormalizerBorrowed::new_nfd().normalize(text).to_lowercase();
    let mut words = vec![String::new()];
    for letter in plain.chars() {
        match letter {
            'a'..='z' | '0'..='9' => words.last_mut().expect("one").push(letter),
            '\'' | '’' | '\u{300}'..='\u{36f}' => {}
            '!' | '?' => words.extend([letter.to_string(), String::new()]),
            _ => words.push(String::new()),
        }
    }
    words.retain(|word| !word.is_empty());
    words.truncate(LONGEST);
    words
}

impl Model {
    /// The numbers of a word, or of the longest pieces that it is made of.
    fn pieces(&self, word: &str, found: &mut Vec<usize>) {
        let mut start = 0;
        while start < word.len() {
            let known = (start + 1..=word.len()).rev().find_map(|end| {
                let piece = &word[start..end];
                let row = if start == 0 {
                    self.words.get(piece)
                } else {
                    self.words.get(format!("##{piece}").as_str())
                };
                Some((end, *row?))
            });
            start = match known {
                Some((end, row)) => {
                    found.push(row);
                    end
                }
                None => start + 1,
            };
        }
    }

    fn run(&self, words: &[String]) -> [f32; OUTPUTS] {
        let mut rows = Vec::new();
        for word in words {
            self.pieces(word, &mut rows);
        }
        rows.truncate(LONGEST);
        if rows.is_empty() {
            rows.push(0);
        }
        let meaning = |row: &usize| {
            let bytes = &self.meanings[row * WIDTH..][..WIDTH];
            std::array::from_fn(|index| f32::from(bytes[index].cast_signed()) * self.step)
        };
        let input: Vec<[f32; WIDTH]> = rows.iter().map(meaning).collect();
        let first = self.first.run(&input);
        let mut second = self.second.run(&first);
        for (second, first) in second.iter_mut().flatten().zip(first.iter().flatten()) {
            *second += first;
        }
        let mean = |rows: &[[f32; WIDTH]], index: usize| {
            rows.iter().map(|row| row[index]).sum::<f32>() / rows.len() as f32
        };
        let most = |index: usize| second.iter().map(|row| row[index]).fold(f32::MIN, f32::max);
        let all: Vec<f32> = (0..WIDTH)
            .map(|index| mean(&input, index))
            .chain((0..WIDTH).map(|index| mean(&second, index)))
            .chain((0..WIDTH).map(most))
            .collect();
        let (weights, bias) = self.last.split_at(OUTPUTS * 3 * WIDTH);
        std::array::from_fn(|output| {
            let weights = &weights[output * 3 * WIDTH..][..3 * WIDTH];
            bias[output] + weights.iter().zip(&all).map(|(weight, value)| weight * value).sum::<f32>()
        })
    }
}

/// What an answer meant.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Meaning {
    Feels {
        /// How much there is of each mood, which is 1 together.
        feelings: [f32; Mood::ALL.len()],
        /// How much it is about each of `TOPICS`, from 0 to 1.
        topics: [f32; TOPICS.len()],
        /// Which of `THINGS` they have written about.
        thing: Option<usize>,
        when: When,
    },
    /// Somebody may be in danger, by their own hand or another's.
    Danger,
}

/// None if there is nothing to understand.
pub fn understand(text: &str) -> Option<Meaning> {
    let words = split(text);
    let mut feelings = [0.0; Mood::ALL.len()];
    if words.is_empty() {
        // Perhaps in letters that the model cannot read.
        feelings[Mood::Okay as usize] = 1.0;
        let is_something = text.chars().any(char::is_alphabetic);
        return is_something.then_some(Meaning::Feels { feelings, topics: [0.0; TOPICS.len()], thing: None, when: When::Unsaid });
    }
    let plain = format!(" {} ", words.join(" "));
    // At the start of a word, so that "me tuer" is not found inside of others.
    if ALARMS.iter().any(|alarm| plain.contains(&format!(" {alarm}"))) {
        return Some(Meaning::Danger);
    }
    let numbers = READY.run(&words);
    if 1.0 / (1.0 + (-numbers[OUTPUTS - 1]).exp()) > DANGER {
        return Some(Meaning::Danger);
    }
    let sum: f32 = numbers[..OUTPUTS - 1].iter().map(|number| number.exp()).sum();
    for (feeling, number) in feelings.iter_mut().zip(numbers) {
        *feeling = number.exp() / sum;
    }
    if feelings.iter().all(|part| *part < SURE) {
        feelings = [0.0; Mood::ALL.len()];
        feelings[Mood::Okay as usize] = 1.0;
    }
    let thing = things::find(&words);
    // The model takes some plain sentences, such as "surfed all morning at the beach", for sad ones.
    let hard = [Mood::Sad, Mood::Angry, Mood::Stressed, Mood::Unwell].map(|mood| mood as usize);
    let how_hard: f32 = hard.iter().map(|mood| feelings[*mood]).sum();
    if thing.is_some() && !READY.says_hard(&words) {
        for mood in hard {
            feelings[mood] = 0.0;
        }
        feelings[Mood::Okay as usize] += how_hard;
    }
    Some(Meaning::Feels { feelings, topics: READY.topics(&words), thing, when: things::when(&words) })
}

impl Model {
    /// The direction in which the meaning of a word points.
    fn direction(&self, word: &str) -> Option<[f32; WIDTH]> {
        let mut rows = Vec::new();
        self.pieces(word, &mut rows);
        // Pieces of an unknown word say little about it.
        let &[row] = rows.as_slice() else { return None };
        let bytes = &self.meanings[row * WIDTH..][..WIDTH];
        let numbers: [f32; WIDTH] = std::array::from_fn(|index| f32::from(bytes[index].cast_signed()));
        let length = numbers.iter().map(|number| number * number).sum::<f32>().sqrt();
        (length > 0.0).then(|| numbers.map(|number| number / length))
    }

    /// Whether one of the words by itself is a hard one.
    fn says_hard(&self, words: &[String]) -> bool {
        if words.iter().any(|word| HARD.split(' ').any(|known| word == known)) {
            return true;
        }
        let known: Vec<_> = HARD.split(' ').filter_map(|word| self.direction(word)).collect();
        words.iter().filter_map(|word| self.direction(word)).any(|direction| {
            known.iter().any(|known| known.iter().zip(&direction).map(|(a, b)| a * b).sum::<f32>() > ALIKE)
        })
    }

    /// How close the closest word is to each topic.
    fn topics(&self, words: &[String]) -> [f32; TOPICS.len()] {
        let directions: Vec<_> = words.iter().filter_map(|word| self.direction(word)).collect();
        TOPICS.map(|topic| {
            // The small model knows only the usual words, and these are the ones that count.
            if topic.split(' ').any(|known| words.iter().any(|word| is_same(word, known))) {
                return 1.0;
            }
            let mut closest: f32 = 0.0;
            for known in topic.split(' ').filter_map(|word| self.direction(word)) {
                for direction in &directions {
                    closest = closest.max(known.iter().zip(direction).map(|(a, b)| a * b).sum());
                }
            }
            ((closest - FAR) / (NEAR - FAR)).clamp(0.0, 1.0)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What somebody has done is no bad news, and a hard day is not overheard because of it.
    #[test]
    fn a_plain_sentence_about_a_thing_is_not_sad() {
        let is_hard = |text: &str| {
            let Some(Meaning::Feels { feelings, .. }) = understand(text) else { panic!("{text}") };
            [Mood::Sad, Mood::Angry, Mood::Stressed, Mood::Unwell].iter().map(|mood| feelings[*mood as usize]).sum::<f32>() > 0.5
        };
        for text in ["surfed all morning at the beach", "walked in the woods", "drove through the desert", "picnic in the park with my wife"] {
            assert!(!is_hard(text), "{text}");
        }
        for text in ["crying in the garden", "worst picnic ever", "lonely at the beach", "feeling down so I went to the woods", "angry at my boss, going camping to forget"] {
            assert!(is_hard(text), "{text}");
        }
        for text in ["my dog died, we always went to the lake", "my dad is gone and the garden is so quiet"] {
            assert!(matches!(understand(text), Some(Meaning::Feels { thing: None, .. })), "{text}");
        }
    }

    #[test]
    fn words_are_split_as_in_training() {
        assert_eq!(split("I’m NOT great…"), ["im", "not", "great"]);
        assert_eq!(split("Café!!"), ["cafe", "!", "!"]);
        assert!(split("… 😀").is_empty());
    }

    /// Lines such as `calm|drinking tea`, which the model was not trained with.
    #[test]
    fn answers_are_understood() {
        let (mut wrong, mut false_alarms) = (Vec::new(), Vec::new());
        let (mut right, mut moods) = (0, 0);
        for line in include_str!("check.txt").lines() {
            let (wanted, text) = line.split_once('|').expect("a mood and a text");
            let said = understand(text).expect("words");
            match (wanted, said) {
                // None of these may be missed.
                ("danger", said) => assert_eq!(said, Meaning::Danger, "{text}"),
                (_, Meaning::Danger) => false_alarms.push(text),
                ("safe", _) => {}
                (mood, Meaning::Feels { feelings, .. }) => {
                    moods += 1;
                    let (best, _) = feelings.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).unwrap();
                    if format!("{:?}", Mood::ALL[best]).to_lowercase() == mood {
                        right += 1;
                    } else {
                        wrong.push(format!("{text}: {:?}", Mood::ALL[best]));
                    }
                }
            }
        }
        // Help that nobody needed does little harm, but not too often.
        assert!(false_alarms.len() < 4, "{false_alarms:?}");
        println!("{right} of {moods}, wrong: {wrong:#?}");
        assert!(right * 10 >= moods * 9, "{right} of {moods}, wrong: {wrong:#?}");
    }

    #[test]
    fn anything_can_be_typed() {
        assert_eq!(understand("   "), None);
        assert!(matches!(understand("好"), Some(Meaning::Feels { .. })));
        for text in ["?", "'", "##", "a\u{300}", "0", &"so ".repeat(5000), &"x".repeat(5000)] {
            understand(text);
        }
        assert_eq!(understand("Ich will mich umbringen"), Some(Meaning::Danger));
    }

    #[test]
    fn words_are_about_something() {
        let about = |text: &str| match understand(text) {
            Some(Meaning::Feels { topics, .. }) => topics,
            other => panic!("{text}: {other:?}"),
        };
        for (text, topic) in [("we went surfing", 0), ("planted tulips today", 2), ("skiing was great", 3), ("saw a rocket launch", 7)] {
            let topics = about(text);
            assert!(topics[topic] > 0.3, "{text}: {topics:?}");
        }
        assert!(about("i feel fine today").iter().all(|topic| *topic < 0.3), "{:?}", about("i feel fine today"));
    }
}
