//! Sanderling: tells processing instructions from the comments that `<?` started before.
//!
//! See <https://html.spec.whatwg.org/#processing-instruction-open-state>.

#[derive(Debug, PartialEq)]
pub(super) enum Read<'a> {
    Instruction {
        target: &'a str,
        data: &'a str,
    },
    /// There is no target, but there could have been one.
    Incomplete,
    /// It is a bogus comment.
    Comment,
}

/// Reads the text between `<` and `>`, which starts with a `?`.
pub(super) fn read(text: &str) -> Read<'_> {
    let text = text.strip_prefix('?').unwrap_or(text);
    if text.is_empty() {
        return Read::Incomplete;
    }
    if !text.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') {
        return Read::Comment;
    }
    let end = text
        .find(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
        .unwrap_or(text.len());
    let (target, rest) = text.split_at(end);
    if target.eq_ignore_ascii_case("xml") || target.eq_ignore_ascii_case("xml-stylesheet") {
        return Read::Comment;
    }
    if !rest.is_empty() && !rest.starts_with(['?', '\t', '\n', '\x0C', ' ']) {
        return Read::Comment;
    }
    let data = rest.trim_start_matches(['\t', '\n', '\x0C', ' ']);
    Read::Instruction {
        target,
        data: data.strip_suffix('?').unwrap_or(data),
    }
}

#[cfg(test)]
mod tests {
    use super::{read, Read};

    #[test]
    fn instructions() {
        for (text, target, data) in [
            ("?foo bar?", "foo", "bar"),
            ("?foo  bar ?", "foo", "bar "),
            ("?foo", "foo", ""),
            ("?foo?", "foo", ""),
            ("?foo??", "foo", "?"),
            ("?foo a??", "foo", "a?"),
            ("?hey?there", "hey", "?there"),
            ("?_foo?", "_foo", ""),
            ("?foo-2_x y?", "foo-2_x", "y"),
            ("?xmlfoo?", "xmlfoo", ""),
        ] {
            assert_eq!(read(text), Read::Instruction { target, data }, "{text}");
        }
    }

    #[test]
    fn comments() {
        for text in ["?xml?", "?XML x", "?Xml-StyleSheet?", "? foo?", "?-foo?", "?f=oo?", "??"] {
            assert_eq!(read(text), Read::Comment, "{text}");
        }
        assert_eq!(read("?"), Read::Incomplete);
    }
}
