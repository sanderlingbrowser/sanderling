//! The models that come with the browser, and which words on a page they belong to.

/// A model that is ready.
#[derive(Debug, PartialEq)]
pub struct Entry {
    /// Its name in addresses.
    pub id: &'static str,
    pub description: &'static str,
    /// What a menu calls it.
    pub label: &'static str,
    /// Words that lead to it, also among a few others. In small letters and singular.
    names: &'static [&'static str],
    /// Words that only lead to it alone, because they mean too much.
    alone: &'static [&'static str],
}

static LIBRARY: [Entry; 3] = [
    Entry {
        id: "rocket-engine",
        description: include_str!("../library/rocket-engine.json"),
        label: "rocket engine",
        names: &[
            "rocket engine",
            "rocket motor",
            "liquid propellant rocket",
            "liquid fuel rocket",
        ],
        alone: &[],
    },
    Entry {
        id: "water-molecule",
        description: include_str!("../library/water-molecule.json"),
        label: "water molecule",
        names: &[
            "water molecule",
            "molecule of water",
            "h2o",
            "dihydrogen monoxide",
        ],
        alone: &["water"],
    },
    Entry {
        id: "animal-cell",
        description: include_str!("../library/animal-cell.json"),
        label: "animal cell",
        names: &[
            "animal cell",
            "eukaryotic cell",
            "human cell",
            "cell organelle",
        ],
        alone: &["organelle", "eukaryote", "cell"],
    },
];

/// Somebody who selects more than this does not mean one thing.
const MOST_WORDS: usize = 8;
const LONGEST: usize = 120;

pub fn get(id: &str) -> Option<&'static Entry> {
    LIBRARY.iter().find(|entry| entry.id == id)
}

/// The model for words that somebody has selected.
pub fn find(words: &str) -> Option<&'static Entry> {
    // A page can select all of itself.
    if words.len() > LONGEST {
        return None;
    }
    let words: Vec<String> = words
        .split(|letter: char| !letter.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(simple)
        .collect();
    if words.is_empty() || words.len() > MOST_WORDS {
        return None;
    }
    let is_in = |name: &&str| {
        let name: Vec<&str> = name.split(' ').collect();
        words
            .windows(name.len())
            .any(|part| part.iter().eq(name.iter()))
    };
    let line = words.join(" ");
    LIBRARY
        .iter()
        .find(|entry| entry.alone.contains(&line.as_str()) || entry.names.iter().any(is_in))
}

/// A word in small letters, singular, and with ordinary digits, as in H₂O.
fn simple(word: &str) -> String {
    let word: String = word
        .to_lowercase()
        .chars()
        .map(|letter| match letter {
            '₀'..='₉' => char::from(b'0' + (letter as u32 - '₀' as u32) as u8),
            _ => letter,
        })
        .collect();
    match word.strip_suffix('s') {
        Some(single) if single.len() > 2 && !single.ends_with('s') => single.to_owned(),
        _ => word,
    }
}
