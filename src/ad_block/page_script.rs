//! Filters such as `example.com##+js(set, name, value)`, which change what a page's scripts can do.
//! Sites that test for ad blockers need them.

use regex::Regex;

/// Does what the filters say. Only pages that have such filters run it.
const SCRIPT: &str = include_str!("page_script.js");

/// Jumps over the ads in YouTube's videos. Only for the filter `+js(youtube)`.
const YOUTUBE: &str = include_str!("youtube.js");

/// What such a filter starts with, after the sites.
pub const START: &str = "+js(";

/// For one page.
#[derive(Default)]
pub struct PageScript {
    /// To run before the page's own scripts. None if there is nothing to do.
    pub source: Option<String>,
    /// Of scripts in the page that must not run.
    blocked: Vec<Pattern>,
}

impl PageScript {
    /// `filters` are like `+js(set, name, value)`.
    pub fn new<'a>(filters: impl Iterator<Item = &'a str>) -> Self {
        let mut script = Self::default();
        let mut others = Vec::new();
        let mut source = String::new();
        for filter in filters {
            let arguments = arguments(filter);
            match arguments.iter().map(String::as_str).collect::<Vec<_>>()[..] {
                // This one takes text out of an element. For scripts the browser can do it itself.
                ["rmnt" | "remove-node-text", "script", text, ..] => {
                    script.blocked.extend(Pattern::new(text));
                }
                ["youtube"] => source = format!("({})();", YOUTUBE.trim_end()),
                _ => others.push(arguments),
            }
        }
        if !others.is_empty() {
            let filters = serde_json::to_string(&others).unwrap_or_default();
            source.push_str(&format!("({})({filters});", SCRIPT.trim_end()));
        }
        script.source = (!source.is_empty()).then_some(source);
        script
    }

    pub fn blocks_some(&self) -> bool {
        !self.blocked.is_empty()
    }

    /// Whether a script that is written in the page must not run.
    pub fn blocks(&self, text: &str) -> bool {
        self.blocked.iter().any(|pattern| pattern.is_match(text))
    }
}

enum Pattern {
    Text(String),
    Regex(Regex),
}

impl Pattern {
    /// None for a regular expression that is wrong, or that needs what is not supported.
    fn new(text: &str) -> Option<Self> {
        let regex = text
            .strip_prefix('/')
            .and_then(|text| text.rsplit_once('/'));
        match regex {
            Some((regex, "")) => Regex::new(regex).ok().map(Self::Regex),
            Some((regex, "i")) => Regex::new(&format!("(?i){regex}")).ok().map(Self::Regex),
            _ => (!text.is_empty()).then(|| Self::Text(text.into())),
        }
    }

    fn is_match(&self, text: &str) -> bool {
        match self {
            Self::Text(part) => text.contains(part),
            Self::Regex(regex) => regex.is_match(text),
        }
    }
}

/// Separated by commas. `\,` is a comma in an argument, and an argument can be in quotes.
fn arguments(filter: &str) -> Vec<String> {
    let inside = filter
        .strip_prefix(START)
        .and_then(|rest| rest.strip_suffix(')'));
    let mut arguments = vec![String::new()];
    let mut before = ' ';
    for character in inside.unwrap_or_default().chars() {
        let last = arguments.last_mut().expect("there is always one");
        match character {
            ',' if before == '\\' => {
                last.pop();
                last.push(',');
            }
            ',' => arguments.push(String::new()),
            _ => last.push(character),
        }
        before = character;
    }
    for argument in &mut arguments {
        let text = argument.trim();
        let text = ['\'', '"', '`']
            .iter()
            .find_map(|quote| text.strip_prefix(*quote)?.strip_suffix(*quote))
            .unwrap_or(text);
        *argument = text.to_owned();
    }
    arguments
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_arguments() {
        assert_eq!(arguments("+js(set, a.b, '')"), ["set", "a.b", ""]);
        assert_eq!(
            arguments(r#"+js(rmnt, script, '"x"')"#),
            ["rmnt", "script", "\"x\""]
        );
        assert_eq!(
            arguments(r"+js(nostif, \,G=null)\,c(K)\,!)"),
            ["nostif", ",G=null),c(K),!"]
        );
    }

    #[test]
    fn blocks_scripts() {
        let filters = [
            "+js(rmnt, script, 'one')",
            r"+js(rmnt, script, /^two.{0\,3}[ab]/i)",
        ];
        let script = PageScript::new(filters.into_iter());
        assert!(script.source.is_none());
        for text in ["x one y", "TWO--A"] {
            assert!(script.blocks(text), "{text}");
        }
        for text in ["One", "x two--a", "two----a"] {
            assert!(!script.blocks(text), "{text}");
        }
        let source = PageScript::new(["+js(set, a, 1)"].into_iter())
            .source
            .unwrap();
        assert!(source.ends_with(r#"})([["set","a","1"]]);"#));
    }
}
