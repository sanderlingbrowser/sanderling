//! How the source calls something, for the message of an error: "g.patch is not a function".
//!
//! Only when the error is thrown, and only from the text around the place: it is read backwards, as the place of a call is at its end.
//! What is not understood gets no name, so that the message says what the value is instead.

use alloc::format;
use alloc::string::String;
use core::ops::Range;

/// How far from the place to read.
const REACH: usize = 300;

/// The longest name worth showing.
const LONGEST: usize = 120;

const VALUE: &str = "(intermediate value)";

/// Before one of these a parenthesis begins an expression, not arguments. None of them is a name either.
const KEYWORDS: [&str; 27] = [
    "await", "case", "catch", "class", "default", "delete", "do", "else", "extends", "for", "function", "if", "in", "instanceof", "new", "of", "return", "switch", "throw",
    "typeof", "void", "while", "with", "yield", "var", "let", "const",
];

fn is_part(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '$' | '#' | '\u{200C}' | '\u{200D}')
}

/// What is called, given where the call is: at the last name of it, or behind it.
pub(crate) fn called(text: &str, at: usize) -> Option<String> {
    let end = at + word(text.get(at..)?);
    let text = Text { text, from: text.floor_char_boundary(at.saturating_sub(REACH)) };
    let (name, _) = text.expression(text.without_question(text.trim(end)?), 0)?;
    shown(name)
}

/// What is constructed by the `new` at this place.
pub(crate) fn constructed(text: &str, at: usize) -> Option<String> {
    let from = at + "new".len();
    let rest = text.get(at..)?.strip_prefix("new")?;
    named(text, from..from + member(rest)?)
}

/// The variable or property at this place, if it is all of an expression.
pub(crate) fn whole(text: &str, at: usize) -> Option<String> {
    let rest = text.get(at..)?;
    let end = member(rest)?;
    let next = rest[end..].trim_start().chars().next();
    if !matches!(next, None | Some(')' | ']' | ',' | ';' | '}')) {
        return None;
    }
    named(text, at..at + end)
}

/// The name of all that is in `range`.
fn named(text: &str, range: Range<usize>) -> Option<String> {
    let start = range.end - text[range.clone()].trim_start().len();
    let (name, from) = Text { text, from: range.start }.expression(range.end, 0)?;
    shown(name).filter(|_| from == Some(start))
}

fn shown(name: String) -> Option<String> {
    (name != VALUE && name.len() <= LONGEST).then_some(name)
}

/// The length of the name that the text begins with.
fn word(text: &str) -> usize {
    text.find(|c| !is_part(c)).unwrap_or(text.len())
}

/// The length of the variable at the start, or what is in parentheses there, with the properties after it.
fn member(text: &str) -> Option<usize> {
    let space = |at: usize| text.len() - text[at..].trim_start().len();
    let mut end = space(0);
    end += match text[end..].chars().next()? {
        '(' => closed(&text[end..])?,
        c if is_part(c) => word(&text[end..]),
        _ => return None,
    };
    loop {
        let next = space(end);
        let rest = &text[next..];
        end = if rest.starts_with('[') {
            next + closed(rest)?
        } else if let Some(name) = rest.strip_prefix('.') {
            let name = next + 1 + (name.len() - name.trim_start().len());
            name + Some(word(&text[name..])).filter(|&n| n > 0)?
        } else {
            return Some(end);
        };
        if end > REACH {
            return None;
        }
    }
}

/// The length of what is in the brackets that the text begins with, and they.
fn closed(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let (mut depth, mut i) = (0usize, 0);
    while i < bytes.len().min(REACH) {
        match bytes[i] {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            quote @ (b'"' | b'\'') => {
                i += 1;
                while *bytes.get(i)? != quote {
                    i += if bytes[i] == b'\\' { 2 } else { 1 };
                }
            }
            // A comment, a pattern or a template: that takes a parser.
            b'/' | b'`' => return None,
            _ => {}
        }
        i += 1;
        if depth == 0 {
            return Some(i);
        }
    }
    None
}

struct Text<'t> {
    text: &'t str,
    /// Nothing before this is looked at.
    from: usize,
}

impl Text<'_> {
    /// The byte before `end`.
    fn last(&self, end: usize) -> Option<u8> {
        (end > self.from).then(|| self.text.as_bytes()[end - 1])
    }

    /// Goes back over space and comments, up to where there is something else.
    fn trim(&self, mut end: usize) -> Option<usize> {
        loop {
            end = self.text.get(..end)?.trim_end().len();
            if end <= self.from {
                return None;
            }
            if !self.text[..end].ends_with("*/") {
                return Some(end);
            }
            end = self.text[..end - 2].rfind("/*")?;
        }
    }

    /// Goes back over the `?.` of an optional call.
    fn without_question(&self, end: usize) -> usize {
        self.text[..end].strip_suffix("?.").map_or(end, str::len)
    }

    /// Where the bracket opens that closes right before `end`.
    fn opening(&self, end: usize) -> Option<usize> {
        let bytes = self.text.as_bytes();
        let (mut depth, mut i) = (0usize, end);
        loop {
            match self.last(i)? {
                b')' | b']' | b'}' => depth += 1,
                b'(' | b'[' | b'{' => depth -= 1,
                quote @ (b'"' | b'\'' | b'`') => i = self.quote(i, quote)? + 1,
                b'/' if self.text[..i].ends_with("*/") => i = self.text[..i - 2].rfind("/*")? + 1,
                _ => {}
            }
            i -= 1;
            if depth == 0 {
                debug_assert!(matches!(bytes[i], b'(' | b'[' | b'{'), "what closes was opened");
                return Some(i);
            }
        }
    }

    /// Where the text in quotes begins that ends right before `end`.
    fn quote(&self, end: usize, quote: u8) -> Option<usize> {
        let bytes = self.text.as_bytes();
        let mut i = end - 1;
        loop {
            i = i.checked_sub(1).filter(|&i| i >= self.from)?;
            if bytes[i] == b'\n' && quote != b'`' {
                return None;
            }
            let escapes = bytes[..i].iter().rev().take_while(|&&b| b == b'\\').count();
            if bytes[i] == quote && escapes.is_multiple_of(2) {
                return Some(i);
            }
        }
    }

    /// The name right before `end`, and where it begins.
    fn name(&self, end: usize) -> Option<(&str, usize)> {
        let start = self.text[..end].trim_end_matches(is_part).len();
        (start < end && start >= self.from).then(|| (&self.text[start..end], start))
    }

    /// Whether what is right before `end` is a value, so that a bracket there is about that.
    fn is_value(&self, end: Option<usize>) -> Option<usize> {
        let end = self.without_question(end?);
        match self.last(end)? {
            b')' | b']' | b'"' | b'\'' | b'`' => Some(end),
            _ => self.name(end).filter(|(name, _)| !KEYWORDS.contains(name)).map(|_| end),
        }
    }

    /// What a property is read of or a call is of.
    fn base(&self, end: usize, depth: usize) -> (String, Option<usize>) {
        self.expression(end, depth).unwrap_or_else(|| (VALUE.into(), None))
    }

    /// How to show the expression that ends at `end`, and where it begins, if that is known.
    fn expression(&self, end: usize, depth: usize) -> Option<(String, Option<usize>)> {
        const DEEPEST: usize = 40;
        if depth > DEEPEST {
            return None;
        }
        let deeper = depth + 1;
        let end = self.trim(end)?;
        match self.last(end)? {
            b')' => {
                let open = self.opening(end)?;
                let Some(of) = self.is_value(self.trim(open)) else {
                    let inside = self.expression(end - 1, deeper).filter(|&(_, start)| start.is_some_and(|start| self.text[open + 1..start].trim().is_empty()));
                    return Some((inside.map_or_else(|| VALUE.into(), |(inside, _)| inside), Some(open)));
                };
                let (of, start) = self.base(of, deeper);
                let new = start.and_then(|start| self.name(self.trim(start)?)).filter(|&(name, _)| name == "new");
                Some(new.map_or_else(|| (format!("{of}(...)"), start), |(_, start)| (VALUE.into(), Some(start))))
            }
            b']' => {
                /// Longer ones are left out.
                const INDEX: usize = 40;
                let open = self.opening(end)?;
                let before = self.trim(open);
                let of = self.is_value(before)?;
                let question = if before == Some(of) { "" } else { "?." };
                let (of, start) = self.base(of, deeper);
                let index = self.text[open + 1..end - 1].trim();
                let quoted = ['"', '\''].into_iter().find_map(|q| index.strip_prefix(q)?.strip_suffix(q)).filter(|name| !name.contains(['"', '\'', '\\']));
                let name = match quoted {
                    Some(name) => format!("{of}{}{name}", if question.is_empty() { "." } else { question }),
                    None if index.len() > INDEX || index.contains('\n') => format!("{of}{question}[...]"),
                    None => format!("{of}{question}[{index}]"),
                };
                Some((name, start))
            }
            quote @ (b'"' | b'\'') => {
                /// The longest text to show.
                const SHORT: usize = 30;
                let start = self.quote(end, quote)?;
                let inside = &self.text[start + 1..end - 1];
                (inside.len() <= SHORT).then(|| (format!("\"{inside}\""), Some(start)))
            }
            _ => {
                let (name, start) = self.name(end)?;
                let before = self.trim(start).map_or(self.from, |end| end);
                let text = &self.text[self.from..before];
                if text.ends_with('.') && !text.ends_with("...") {
                    let of = self.without_question(before);
                    let (of, dot) = if of < before { (of, "?.") } else { (before - 1, ".") };
                    let (of, start) = self.base(of, deeper);
                    return Some((format!("{of}{dot}{name}"), start));
                }
                let number = name.starts_with(|c: char| c.is_ascii_digit());
                if KEYWORDS.contains(&name) || text.ends_with('\\') || number && !name.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                Some((if name == "super" { VALUE.into() } else { name.into() }, Some(start)))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The place of a call is at `@`, which is not part of the text.
    fn call(text: &str) -> Option<String> {
        let at = text.find('@').expect("a place");
        called(&text.replace('@', ""), at)
    }

    #[test]
    fn calls() {
        for (text, name) in [
            ("g.@patch()", "g.patch"),
            ("@u()", "u"),
            ("x = @u()", "u"),
            ("g[k]@()", "g[k]"),
            ("g['patch']@()", "g.patch"),
            ("a.b?.[k]@()", "a.b?.[k]"),
            ("g?.@patch()", "g?.patch"),
            ("g.f()@()", "g.f(...)"),
            ("g.f(\")\", '(').@q()", "g.f(...).q"),
            ("g.f(1)(2).@q()", "g.f(...)(...).q"),
            ("(g.patch)@()", "g.patch"),
            ("((g . patch))@()", "g.patch"),
            ("(g).@patch()", "g.patch"),
            ("g /* a ) */ . @patch ()", "g.patch"),
            ("g\n  .a\n  .@patch()", "g.a.patch"),
            ("return this.@foo()", "this.foo"),
            ("if (x) g.@patch()", "g.patch"),
            ("[...g.@patch()]", "g.patch"),
            ("[...@u()]", "u"),
            ("g.patch@`x`", "g.patch"),
            ("new Date().@foo()", "(intermediate value).foo"),
            ("new a.B(1).c.@foo()", "(intermediate value).c.foo"),
            ("new (class {})().@foo()", "(intermediate value).foo"),
            ("(a || b).@foo()", "(intermediate value).foo"),
            ("(function () {}).@foo()", "(intermediate value).foo"),
            ("super.@foo()", "(intermediate value).foo"),
            ("[1, 2].@foo()", "(intermediate value).foo"),
            ("/x/.@foo()", "(intermediate value).foo"),
            ("\"abc\".@foo()", "\"abc\".foo"),
            ("(1).@foo()", "1.foo"),
            ("o.@#p()", "o.#p"),
            ("g.@\u{e9}t\u{e9}()", "g.\u{e9}t\u{e9}"),
            ("g.a[g.a.length - 1]@()", "g.a[g.a.length - 1]"),
            ("g.nope?.@()", "g.nope"),
        ] {
            assert_eq!(call(text).as_deref(), Some(name), "{text}");
        }
        for text in ["(a || b)@()", "(0, u)@()", "(() => {})@()", "[1, 2]@()", "@()", "}@()", "'@()", ")@()", "x`)`]@()", "*/@()"] {
            assert_eq!(call(text), None, "{text}");
        }
    }

    #[test]
    fn constructions() {
        for (text, name) in [("new g.X", Some("g.X")), ("new u(1, 2)", Some("u")), ("new g[k](1)", Some("g[k]")), ("new (g.X)", Some("g.X")), ("new (a || b)", None), ("new (() => 1)", None), ("super(1)", None), ("new", None)] {
            assert_eq!(constructed(text, 0).as_deref(), name, "{text}");
        }
    }

    #[test]
    fn iterated() {
        for (text, name) in [("g)", Some("g")), ("g.num]", Some("g.num")), ("g || []]", None), ("g.f()]", None), ("a ? b : c)", None), ("this.list, 1]", Some("this.list")), ("1)", Some("1"))] {
            assert_eq!(whole(text, 0).as_deref(), name, "{text}");
        }
    }

    /// Any text, from any place: no panic, whatever is in it.
    #[test]
    fn anything() {
        const PARTS: [&str; 26] = ["(", ")", "[", "]", "{", "}", "'", "\"", "`", "\\", "/*", "*/", "/", ".", "?.", "...", "new", " ", "\n", "a", "\u{e9}", "\u{1F600}", "1", "#", ",", "if"];
        let mut seed = 1u64;
        for _ in 0..200_000 {
            let mut text = String::new();
            for _ in 0..12 {
                seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                text.push_str(PARTS[(seed >> 33) as usize % PARTS.len()]);
            }
            for at in 0..=text.len() + 1 {
                _ = (called(&text, at), constructed(&text, at), whole(&text, at));
            }
        }
    }

    #[test]
    fn long_comment_before() {
        for spaces in 0..4 {
            let text = format!("/*{}*/{}bad()", "\u{4e2d}".repeat(200), " ".repeat(spaces));
            assert_eq!(called(&text, text.len() - 2).as_deref(), Some("bad"), "{spaces}");
        }
    }

    #[test]
    fn letters_of_several_bytes_far_before() {
        for more in 0..4 {
            let text = format!("'{}{}'; g.@patch()", "\u{4e2d}".repeat(200), "a".repeat(more));
            assert_eq!(call(&text).as_deref(), Some("g.patch"), "{more}");
        }
    }
}
