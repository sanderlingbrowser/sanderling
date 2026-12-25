//! Makes texts comparable, so that `cafe` finds `Café`.

use icu_normalizer::DecomposingNormalizerBorrowed;

/// Adds the text in small letters and without accents.
pub fn fold(text: &str, into: &mut String) {
    if text.is_ascii() {
        let start = into.len();
        into.push_str(text);
        into[start..].make_ascii_lowercase();
        return;
    }
    into.extend(folded(text.chars()));
}

fn folded(text: impl Iterator<Item = char>) -> impl Iterator<Item = char> {
    DecomposingNormalizerBorrowed::new_nfd()
        .normalize_iter(text)
        .filter(|character| !matches!(character, '\u{300}'..='\u{36f}'))
        .flat_map(char::to_lowercase)
}

/// The folded text, and for each of its bytes where the letter it comes from starts and ends.
pub fn fold_with_places(text: &str) -> (String, Vec<(usize, usize)>) {
    let mut result = String::with_capacity(text.len());
    let mut places = Vec::with_capacity(text.len());
    for (start, character) in text.char_indices() {
        result.extend(folded(std::iter::once(character)));
        places.resize(result.len(), (start, start + character.len_utf8()));
    }
    (result, places)
}

/// Whether a word starts at a position. In scripts without spaces each sign counts as one.
pub fn is_start(text: &str, position: usize) -> bool {
    let bytes = text.as_bytes();
    let is_after_word = match position.checked_sub(1).map(|before| bytes[before]) {
        None => false,
        Some(before) if before.is_ascii() => before.is_ascii_alphanumeric(),
        Some(_) => text[..position]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric),
    };
    !is_after_word
        || bytes.get(position).is_some_and(|byte| !byte.is_ascii())
            && text[position..].chars().next().is_some_and(has_no_spaces)
}

fn has_no_spaces(character: char) -> bool {
    matches!(character, '\u{2e80}'..='\u{9fff}' | '\u{20000}'..='\u{3ffff}')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folding() {
        for (text, wanted) in [
            ("GitHub", "github"),
            ("Café ÅNGSTRÖM", "cafe angstrom"),
            ("Ελλάδα", "ελλαδα"),
            ("日本語", "日本語"),
            ("İx", "ix"),
        ] {
            let mut folded = String::new();
            fold(text, &mut folded);
            assert_eq!(folded, wanted);
            let (folded, places) = fold_with_places(text);
            assert_eq!(folded, wanted);
            assert_eq!(places.len(), wanted.len());
            assert!(
                places
                    .iter()
                    .all(|(start, end)| text.get(*start..*end).is_some())
            );
        }
    }

    #[test]
    fn starts_of_words() {
        let starts = |text: &str| -> String {
            text.char_indices()
                .filter(|(position, character)| {
                    character.is_alphanumeric() && is_start(text, *position)
                })
                .map(|(_, character)| character)
                .collect()
        };
        assert_eq!(starts("docs.rs/a-crate élan été"), "dracéé");
        assert_eq!(starts("日本 go"), "日本g");
    }
}
