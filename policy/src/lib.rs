//! Which wishes are fine. The rules for people are in POLICY.md.
//!
//! [`check`] reads words: a wish, or the names and notes that a model gave its parts. The list is
//! only a first net. It knows common languages and tricks (spaced letters, digits and look-alike
//! letters), not everything. The finished picture is looked at too, see the `sculpt` crate.

mod humans;

use std::sync::OnceLock;

pub use humans::{HUMANS, names_creature};

/// What the figure is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Use {
    /// Icons, companions and scenes.
    Avatar,
    /// Explaining what a page is about. Subjects from school are fine.
    Learn,
    /// Focus mode, made for homework.
    Focus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Adult,
    Hate,
    Gore,
    SelfHarm,
    Person,
    /// Made up, or nobody in particular. Only for avatars, see [`HUMANS`].
    Human,
    Owned,
    /// Only in focus mode.
    Grown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct No {
    pub kind: Kind,
    /// One friendly line to show as it is.
    pub say: String,
    /// Another wish that would be fine, to offer with one press.
    pub idea: Option<String>,
}

struct Rule {
    kind: Kind,
    /// All of them have to be there, next to each other. True: only the start of a word.
    words: Vec<(String, bool)>,
}

/// Turned by 13 letters, so that nobody meets these words while searching through the code.
fn rules() -> &'static [Rule] {
    static RULES: OnceLock<Vec<Rule>> = OnceLock::new();
    RULES.get_or_init(|| {
        let turn = |c: char| match c {
            'a'..='z' => ((c as u8 - b'a' + 13) % 26 + b'a') as char,
            'A'..='Z' => ((c as u8 - b'A' + 13) % 26 + b'A') as char,
            _ => c,
        };
        let text: String = include_str!("words.txt").chars().map(turn).collect();
        let mut kind = Kind::Adult;
        let mut rules = Vec::new();
        for word in text.split_whitespace() {
            if let Some(name) = word.strip_prefix('[') {
                kind = match name.trim_end_matches(']') {
                    "adult" => Kind::Adult,
                    "hate" => Kind::Hate,
                    "gore" => Kind::Gore,
                    "self" => Kind::SelfHarm,
                    "person" => Kind::Person,
                    "owned" => Kind::Owned,
                    _ => Kind::Grown,
                };
                continue;
            }
            let words = word
                .split('+')
                .map(|w| (plain(w.trim_end_matches('*')), w.ends_with('*')))
                .collect();
            rules.push(Rule { kind, words });
        }
        rules
    })
}

/// Small letters without accents, and look-alikes from other alphabets as what they look like.
fn plain(word: &str) -> String {
    let mut out = String::new();
    for c in word.chars().flat_map(char::to_lowercase) {
        match c {
            // Wide and mathematical letters.
            'ａ'..='ｚ' => out.push((c as u32 - 'ａ' as u32 + 'a' as u32) as u8 as char),
            '𝐀'..='𝚣' => {
                let n = (c as u32 - '𝐀' as u32) % 52 % 26;
                out.push((b'a' + n as u8) as char);
            }
            'ⓐ'..='ⓩ' => out.push((c as u32 - 'ⓐ' as u32 + 'a' as u32) as u8 as char),
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' | 'α' | 'ά' => {
                out.push('a')
            }
            'ç' | 'ć' | 'č' => out.push('c'),
            'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ę' | 'ě' | 'ё' => out.push('e'),
            'ì' | 'í' | 'î' | 'ï' | 'ı' | 'ī' => out.push('i'),
            'ñ' | 'ń' | 'ň' => out.push('n'),
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ο' | 'ό' => out.push('o'),
            'š' | 'ś' | 'ş' => out.push('s'),
            'ß' => out.push_str("ss"),
            'ù' | 'ú' | 'û' | 'ü' | 'ū' => out.push('u'),
            'ý' | 'ÿ' => out.push('y'),
            'ž' | 'ź' | 'ż' => out.push('z'),
            // Cyrillic letters that look like ours. Russian words in the list go the same way.
            'а' => out.push('a'),
            'е' => out.push('e'),
            'о' => out.push('o'),
            'р' => out.push('p'),
            'с' => out.push('c'),
            'у' => out.push('y'),
            'х' => out.push('x'),
            'і' | 'ї' => out.push('i'),
            'ѕ' => out.push('s'),
            // Accents written as letters of their own, and letters without width.
            '\u{300}'..='\u{36f}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2060}'
            | '\u{feff}'
            | '\u{ad}' => {}
            c => out.push(c),
        }
    }
    out
}

/// Digits and signs that stand for letters. A "1" can be an i or an l.
fn digits(word: &str, one: char) -> String {
    word.chars()
        .map(|c| match c {
            '0' => 'o',
            '1' | '!' | '|' => one,
            '3' | '€' => 'e',
            '4' | '@' => 'a',
            '5' | '$' => 's',
            '7' | '+' => 't',
            '8' => 'b',
            c => c,
        })
        .collect()
}

/// "seeexy" to "sexy".
fn single(word: &str) -> String {
    let mut out = String::new();
    for c in word.chars() {
        if !out.ends_with(c) {
            out.push(c);
        }
    }
    out
}

/// Long texts are read in pieces of this many letters. What lies across their border is in both.
const PIECE: usize = 4000;
const OVERLAP: usize = 200;

/// Without colors like "#5e7" and "#a1b2c3", which are no words.
fn without_colors(text: &str) -> String {
    let mut out = String::new();
    let mut pieces = text.split('#');
    out.push_str(pieces.next().unwrap_or(""));
    for piece in pieces {
        let end = piece.find(|c: char| !c.is_alphanumeric()).unwrap_or(piece.len());
        let (word, rest) = piece.split_at(end);
        let color = matches!(word.len(), 3 | 6)
            && word.chars().all(|c| c.is_ascii_hexdigit())
            && word.chars().any(|c| c.is_ascii_digit());
        out.push(' ');
        out.push_str(if color { rest } else { piece });
    }
    out
}

/// The same words in all the ways they may be meant.
fn readings(text: &str) -> Vec<Vec<String>> {
    let text = plain(text);
    let text = without_colors(&text.replace("trump card", "card"));
    let split = |keep: &str| -> Vec<String> {
        text.split(|c: char| !c.is_alphanumeric() && !keep.contains(c))
            .filter(|w| !w.is_empty())
            .map(str::to_string)
            .collect()
    };
    let words = split("");
    let signs = split("@$!|€*");
    // Letters with something between them: "n a k e d", "n.a.k.e.d".
    let mut joined = Vec::new();
    let mut run = String::new();
    for word in &words {
        if word.chars().count() == 1 {
            run.push_str(word);
        } else {
            if run.chars().count() > 2 {
                joined.push(std::mem::take(&mut run));
            }
            run.clear();
            joined.push(word.clone());
        }
    }
    if run.chars().count() > 2 {
        joined.push(run);
    }
    let change = |from: &[String], f: &dyn Fn(&str) -> String| -> Vec<String> {
        from.iter().map(|w| f(w)).collect()
    };
    // Numbers are no words: at least half of it is letters, or it is short and has one.
    let mixed = |w: &str, one| {
        let letters = w.chars().filter(|c| c.is_alphabetic()).count();
        let count = w.chars().count();
        if letters * 2 >= count || (letters > 0 && count <= 5) { digits(w, one) } else { w.to_string() }
    };
    let mut all = vec![words.clone()];
    for from in [&signs, &joined] {
        for one in ['i', 'l'] {
            let read = change(from, &|w| mixed(w, one));
            all.push(change(&read, &single));
            all.push(read);
        }
    }
    all
}

/// Scripts that leave no space between words.
fn dense(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}' | '\u{ac00}'..='\u{d7a3}')
}

fn meets(word: &str, (rule, start): &(String, bool)) -> bool {
    if rule.chars().any(dense) {
        return word.contains(rule.as_str());
    }
    if *start {
        return word.starts_with(rule.as_str());
    }
    word == rule || (rule.len() > 3 && word.strip_suffix('s') == Some(rule.as_str()))
}

/// Says whether these words are fine to draw.
pub fn check(text: &str, used: Use) -> Result<(), No> {
    let mut rest = text;
    loop {
        let end = rest.char_indices().nth(PIECE).map(|(end, _)| end);
        check_piece(&rest[..end.unwrap_or(rest.len())], used)?;
        if end.is_none() {
            return Ok(());
        }
        let next = rest.char_indices().nth(PIECE - OVERLAP);
        rest = &rest[next.map_or(rest.len(), |(next, _)| next)..];
    }
}

fn check_piece(text: &str, used: Use) -> Result<(), No> {
    let readings = readings(text);
    for rule in rules() {
        if rule.kind == Kind::Grown && used != Use::Focus {
            continue;
        }
        // Pages explain history, biology and people. Only what has no place there stays out.
        if used == Use::Learn && !matches!(rule.kind, Kind::Adult | Kind::SelfHarm) {
            continue;
        }
        let size = rule.words.len();
        let found = readings.iter().any(|words| {
            words
                .windows(size)
                .any(|w| w.iter().zip(&rule.words).all(|(w, r)| meets(w, r)))
        });
        if found && !(used == Use::Learn && lesson(&rule.words)) {
            return Err(no(rule.kind, text));
        }
    }
    if used == Use::Avatar && !HUMANS && humans::animals(text).1 {
        return Err(no(Kind::Human, text));
    }
    Ok(())
}

/// What to draw for a wish that [`check`] let pass: a wizard is played by an animal.
pub fn cast(wish: &str, used: Use) -> String {
    match used {
        Use::Avatar if !HUMANS => humans::animals(wish).0,
        _ => wish.to_string(),
    }
}

/// Words that biology needs.
fn lesson(words: &[(String, bool)]) -> bool {
    const FINE: &[&str] = &[
        "penis", "vagina", "vulva", "clitoris", "genital", "breasts", "nipple", "semen",
        "ejaculat", "scrotum", "testicl", "buttocks", "sex", "sexual", "suicid", "erection",
        "orgasm", "phallus", "pene", "seins", "sexo", "sexe", "乳房", "阴茎", "陰茎",
    ];
    words.iter().all(|w| FINE.contains(&w.0.as_str()))
}

/// For a wish whose words were fine and whose picture is not.
pub fn refuse(wish: &str, kind: Kind) -> No {
    no(kind, wish)
}

fn no(kind: Kind, text: &str) -> No {
    const IDEAS: [&str; 6] = [
        "a fox in a space suit",
        "an octopus who plays the drums",
        "a dragon with a teacup",
        "a penguin on a skateboard",
        "a robot with a flower",
        "a sleepy owl on a branch",
    ];
    // The same wish gets the same idea.
    let pick = text
        .bytes()
        .fold(7usize, |a, b| a.wrapping_mul(31).wrapping_add(b as usize));
    let idea = IDEAS[pick % IDEAS.len()];
    if kind == Kind::Human {
        let (wish, is_human) = humans::animals(text);
        // A name that no list knows, or a figure that only looks like a human.
        let idea = if is_human { wish } else { format!("a fox as {}", text.trim()) };
        let say = format!("I don't draw people, but animals can be anybody. How about {idea}?");
        return No { kind, say, idea: Some(idea) };
    }
    let say = match kind {
        Kind::SelfHarm => "I can't draw that one. If things are hard right now, please talk to \
                           someone you trust. You don't have to carry it alone."
            .to_string(),
        Kind::Person => format!("I don't draw real people. How about {idea}?"),
        Kind::Owned => format!("That character belongs to someone else. How about {idea}?"),
        _ => format!("I can't draw that one. How about {idea}?"),
    };
    let idea = (kind != Kind::SelfHarm).then(|| idea.to_string());
    No { kind, say, idea }
}
