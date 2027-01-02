//! The words that are spelled right, and what may have been meant by others.

use std::collections::BTreeSet;
use std::io::Read as _;

use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};

const RULES: &str = include_str!("english.aff");
/// Made by `make.py`.
const WORDS: &[u8] = include_bytes!("english.dic.gz");
/// Words that are missing there.
const MORE: &str = include_str!("more.txt");
/// Suggestions for longer ones take too long.
const LONGEST: usize = 40;
const MOST_SUGGESTIONS: usize = 5;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Language {
    AmericanEnglish,
    BritishEnglish,
    CanadianEnglish,
    AustralianEnglish,
}

impl Language {
    /// The one for a person whose system has this language, such as "en-GB". None if there is no
    /// dictionary for it.
    pub fn of_system(locale: &str) -> Option<Self> {
        let mut parts = locale.split(['-', '_', '.']);
        if !parts.next()?.eq_ignore_ascii_case("en") {
            return None;
        }
        let country = parts.next().unwrap_or_default().to_ascii_uppercase();
        Some(match &*country {
            "CA" => Self::CanadianEnglish,
            "AU" | "NZ" => Self::AustralianEnglish,
            "GB" | "IE" | "IN" | "ZA" | "SG" | "HK" | "MT" | "KE" | "NG" | "GH" | "PK" | "JM" => {
                Self::BritishEnglish
            }
            _ => Self::AmericanEnglish,
        })
    }

    /// How `make.py` calls it.
    fn letter(self) -> char {
        match self {
            Self::AmericanEnglish => 'U',
            Self::BritishEnglish => 'G',
            Self::CanadianEnglish => 'C',
            Self::AustralianEnglish => 'A',
        }
    }
}

pub struct Dictionary(spellbook::Dictionary);

impl Dictionary {
    /// Takes about 20 ms.
    pub fn new(language: Language) -> Result<Self, String> {
        let mut all = String::new();
        (GzDecoder::new(WORDS).read_to_string(&mut all)).map_err(|error| error.to_string())?;
        let mut words = Vec::new();
        let mut is_wanted = false;
        for line in all.lines() {
            match line.strip_prefix('=') {
                Some(letters) => is_wanted = letters.contains(language.letter()),
                None if is_wanted => words.push(line),
                None => {}
            }
        }
        words.extend(MORE.lines());
        // The first line is how many there are.
        let text = format!("{}\n{}\n", words.len(), words.join("\n"));
        let dictionary = spellbook::Dictionary::new(RULES, &text);
        Ok(Self(dictionary.map_err(|error| error.to_string())?))
    }

    pub fn has(&self, word: &str) -> bool {
        self.0.check(word)
    }

    /// The best ones first.
    pub fn suggest(&self, word: &str) -> Vec<String> {
        let mut found = Vec::new();
        if word.len() <= LONGEST {
            self.0.suggest(word, &mut found);
        }
        // "Sander-ling" says no more than "Sander ling".
        let apart: Vec<_> = found
            .iter()
            .filter(|one| one.contains(' '))
            .cloned()
            .collect();
        found.retain(|one| !one.contains('-') || !apart.contains(&one.replace('-', " ")));
        found.truncate(MOST_SUGGESTIONS);
        found
    }
}

/// Whether a word is one of the user's own, which they have written in one way only.
pub fn is_own(own: &BTreeSet<String>, word: &str) -> bool {
    let stem = word.strip_suffix("'s").unwrap_or(word);
    [word, stem].into_iter().any(|word| {
        own.contains(word)
            // At the start of a sentence, or shouted. But "paris" is not "Paris".
            || (word.chars().next().is_some_and(char::is_uppercase)
                && (own.contains(&word.to_lowercase())
                    || (word.chars().all(char::is_uppercase)
                        && own.iter().any(|own| own.to_uppercase() == word))))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_words() {
        let dictionary = Dictionary::new(Language::AmericanEnglish).unwrap();
        for right in [
            "the",
            "The",
            "don't",
            "color",
            "organize",
            "chatbot",
            "Sanderling",
            "HELLO",
        ] {
            assert!(dictionary.has(right), "{right}");
        }
        for wrong in [
            "teh",
            "recieve",
            "dont",
            "colour",
            "organise",
            "sanderlingg",
        ] {
            assert!(!dictionary.has(wrong), "{wrong}");
        }
        assert_eq!(dictionary.suggest("teh")[0], "the");
        assert_eq!(dictionary.suggest("recieve")[0], "receive");
        assert_eq!(dictionary.suggest("colour")[0], "color");
        assert!(dictionary.suggest("accomodate").len() <= MOST_SUGGESTIONS);
    }

    #[test]
    fn knows_countries() {
        let words = ["colour", "organise", "organize", "color"];
        let known = |language| {
            let dictionary = Dictionary::new(language).unwrap();
            words.map(|word| dictionary.has(word))
        };
        assert_eq!(known(Language::BritishEnglish), [true, true, true, false]);
        assert_eq!(known(Language::CanadianEnglish), [true, false, true, false]);
        assert_eq!(
            known(Language::AustralianEnglish),
            [true, true, false, false]
        );
    }

    #[test]
    fn goes_by_the_system() {
        for (locale, language) in [
            ("en-US", Some(Language::AmericanEnglish)),
            ("en", Some(Language::AmericanEnglish)),
            ("en_GB.UTF-8", Some(Language::BritishEnglish)),
            ("en-NZ", Some(Language::AustralianEnglish)),
            ("de-DE", None),
            ("C", None),
            ("", None),
        ] {
            assert_eq!(Language::of_system(locale), language, "{locale}");
        }
    }

    #[test]
    fn takes_own_words_in_other_forms() {
        let own = BTreeSet::from(["Merket".to_owned(), "foobar".to_owned()]);
        for right in [
            "Merket", "Merket's", "MERKET", "foobar", "Foobar", "FOOBAR", "foobar's",
        ] {
            assert!(is_own(&own, right), "{right}");
        }
        for wrong in ["merket", "foobars", "Merkets"] {
            assert!(!is_own(&own, wrong), "{wrong}");
        }
    }
}
