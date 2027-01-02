/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: the style sheets inside of WebVTT files (`STYLE`). What they name with
//! `::cue(…)` are elements in the shadow tree of the video, so their rules are written anew for a
//! sheet in there. Rules about anything else are left out, as is a sheet that could load a file.

/// The class of the element around the text of a cue, see `media-controls.css`.
const CUE: &str = ".cue-text";
const REGION: &str = ".cue-region";

/// Returns a sheet whose rules are all about what is inside of a cue, or about a region.
pub fn rewrite(sheet: &str) -> String {
    let sheet = without_comments(sheet);
    let lower = sheet.to_ascii_lowercase();
    // With a backslash, the other words could be spelled in another way.
    if ["\\", "url", "image", "src(", "@import"].iter().any(|word| lower.contains(word)) {
        return String::new();
    }
    // What follows would be read in another way than by the style engine.
    if sheet.contains("/*") || sheet.contains("*/") || !is_whole(&sheet) {
        return String::new();
    }
    let mut result = String::new();
    let mut rest = &*sheet;
    while let Some(start) = find(rest, '{') {
        let Some(length) = find(&rest[start + 1..], '}') else {
            break;
        };
        let end = start + 1 + length;
        let body = &rest[start + 1..end];
        if let Some(selectors) = selectors(rest[..start].trim()) &&
            !body.contains(['{', '<'])
        {
            result.push_str(&format!("{selectors}{{{body}}}\n"));
        }
        rest = &rest[end + 1..];
    }
    result
}

fn without_comments(sheet: &str) -> String {
    let mut result = String::new();
    let mut rest = sheet;
    while let Some((before, after)) = rest.split_once("/*") {
        result.push_str(before);
        // Or else what is beside of it could become one word, or a new comment.
        result.push(' ');
        rest = after.split_once("*/").map_or("", |(_, rest)| rest);
    }
    result + rest
}

/// Whether every bracket and quote has its other half, and no quote goes on in another line. The
/// style engine and `find` would see different ends of rules otherwise.
fn is_whole(sheet: &str) -> bool {
    let mut ends = Vec::new();
    let mut quote = None;
    for letter in sheet.chars() {
        match quote {
            Some(_) if matches!(letter, '\n' | '\r' | '\x0c') => return false,
            Some(open) if letter == open => quote = None,
            Some(_) => {},
            None => match letter {
                '"' | '\'' => quote = Some(letter),
                '(' => ends.push(')'),
                '[' => ends.push(']'),
                '{' => ends.push('}'),
                ')' | ']' | '}' if ends.pop() != Some(letter) => return false,
                _ => {},
            },
        }
    }
    quote.is_none() && ends.is_empty()
}

/// Where that stands first, not inside of brackets or quotes.
fn find(text: &str, wanted: char) -> Option<usize> {
    let mut depth = 0;
    let mut quote = None;
    for (index, letter) in text.char_indices() {
        match quote {
            Some(open) if letter == open => quote = None,
            Some(_) => {},
            None if depth == 0 && letter == wanted => return Some(index),
            None => match letter {
                '"' | '\'' => quote = Some(letter),
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => depth -= 1,
                _ => {},
            },
        }
    }
    None
}

fn selectors(list: &str) -> Option<String> {
    let mut result = Vec::new();
    let mut rest = list;
    loop {
        let end = find(rest, ',').unwrap_or(rest.len());
        result.push(selector(rest[..end].trim())?);
        match rest.get(end + 1..) {
            Some(more) => rest = more,
            None => return Some(result.join(",")),
        }
    }
}

fn selector(text: &str) -> Option<String> {
    let text = text.strip_prefix("video").unwrap_or(text);
    let (own, text) = match text.strip_prefix("::cue-region") {
        Some(text) => (REGION, text),
        None => (CUE, text.strip_prefix("::cue")?),
    };
    if text.is_empty() {
        return Some(own.to_owned());
    }
    let inner = text.strip_prefix('(')?;
    let end = find(inner, ')')?;
    let inner = inner[..end].trim();
    if end + 2 != text.len() || inner.is_empty() || own == REGION {
        return None;
    }
    let mut parts = Vec::new();
    let mut rest = inner;
    loop {
        let end = find(rest, ',').unwrap_or(rest.len());
        parts.push(format!("{own} {}", object(rest[..end].trim())?));
        match rest.get(end + 1..) {
            Some(more) => rest = more,
            None => return Some(parts.join(",")),
        }
    }
}

/// The names of WebVTT's own objects stand for the elements that `getCueAsHTML()` makes of them.
fn object(selector: &str) -> Option<String> {
    // With one of these in front, it would be about what is beside the cue. `&` is no part of it.
    if selector.is_empty() ||
        selector.starts_with(['+', '~', '>', '|']) ||
        selector.contains([':', ';', '<', '{', '}', '@', '&'])
    {
        return None;
    }
    let mut result = String::new();
    let mut depth = 0;
    let mut letters = selector.chars().peekable();
    let mut before = ' ';
    while let Some(letter) = letters.next() {
        if depth > 0 || !(letter.is_ascii_alphabetic() || matches!(letter, '-' | '_')) {
            match letter {
                '[' => depth += 1,
                ']' => depth -= 1,
                _ => {},
            }
            before = letter;
            result.push(letter);
            continue;
        }
        let mut name = letter.to_string();
        while let Some(next) =
            letters.next_if(|next| next.is_ascii_alphanumeric() || matches!(next, '-' | '_'))
        {
            name.push(next);
        }
        result.push_str(match &*name {
            name if matches!(before, '.' | '#') => name,
            "v" => "span[title]",
            "c" => "span",
            "lang" => "span[lang]",
            name => name,
        });
        before = ' ';
    }
    Some(result.replace("[voice", "[title"))
}

#[cfg(test)]
mod tests {
    use super::rewrite;

    #[test]
    fn rules_are_for_cues_only() {
        let sheet = "/* a */ ::cue { color: red; }\n.root { display: none }\n\
                     ::cue(b), ::cue(.loud i) { color: lime }\n\
                     ::cue(v[voice=\"Ann, b\"]) { color: blue }\n\
                     ::cue, div { color: pink }\n@media all { ::cue { color: pink } }\n\
                     ::cue(.cv-v) { color: cyan } ::cue-region { opacity: 0.5 } ::cue(:past) { color: pink }";
        assert_eq!(
            rewrite(sheet),
            ".cue-text{ color: red; }\n\
             .cue-text b,.cue-text .loud i{ color: lime }\n\
             .cue-text span[title][title=\"Ann, b\"]{ color: blue }\n\
             .cue-text .cv-v{ color: cyan }\n\
             .cue-region{ opacity: 0.5 }\n"
        );
    }

    #[test]
    fn nothing_outside_of_cues_is_reached() {
        for sheet in [
            "::cue(+ div) { color: red }",
            "::cue(b, ~ .controls) { color: red }",
            "::cue(> b) { color: red }",
            "::cue(&) { color: red }",
            "::cue(b} .root) { color: red }",
            "::cue(b) .root { color: red }",
            "::cue .root { color: red }",
            "::cue(b), .root { color: red }",
            "::cue([title=\"\n{} .root {} x\"]) { color: red }",
            "::cue { color: \"\n} .root, x\" }",
            "::cue { color: red //**/* } ::cue { */ } ",
            "::cue { color: 'red }",
            "::cue { color: red [} ] } .root { x: ] }",
        ] {
            assert_eq!(rewrite(sheet), "", "{sheet}");
        }
    }

    #[test]
    fn nothing_is_loaded() {
        assert_eq!(rewrite("::cue { background: URL(https://example.com/a) }"), "");
        assert_eq!(rewrite("::cue { background: \\75 rl(a) }"), "");
        assert_eq!(rewrite("::cue { color: red"), "");
    }
}
