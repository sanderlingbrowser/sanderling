//! Cuts the source into tokens.

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Token<'a> {
    Word(&'a str),
    Float(f32),
    Int(i32),
    Uint(u32),
    Sign(&'static str),
    End,
}

/// The tokens of a shader and what its preprocessor lines say.
#[derive(Default)]
pub struct Source<'a> {
    pub tokens: Vec<Token<'a>>,
    pub draw_buffers: bool,
}

/// Longer ones come before those that they begin with.
const SIGNS: [&str; 46] = [
    "<<=", ">>=", "++", "--", "<<", ">>", "<=", ">=", "==", "!=", "&&", "||", "^^", "+=", "-=",
    "*=", "/=", "%=", "&=", "|=", "^=", "(", ")", "[", "]", "{", "}", ".", ",", ";", ":", "?", "=",
    "+", "-", "*", "/", "%", "<", ">", "!", "~", "&", "|", "^", "#",
];

pub fn read(text: &str) -> Result<Source<'_>, String> {
    let mut source = Source::default();
    source.tokens.reserve(text.len() / 4);
    let mut rest = text;
    loop {
        rest = rest.trim_start();
        let Some(&first) = rest.as_bytes().first() else {
            break;
        };
        let length = match first {
            // The code that ANGLE adds chooses a precision in this way, which means nothing here.
            b'#' => {
                let line = rest.lines().next().unwrap_or_default();
                read_directive(line, &mut source);
                line.len()
            }
            b'/' if rest.starts_with("//") => rest.find('\n').unwrap_or(rest.len()),
            b'/' if rest.starts_with("/*") => {
                rest[2..].find("*/").ok_or("a comment does not end")? + 4
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                let length = word_length(rest);
                source.tokens.push(Token::Word(&rest[..length]));
                length
            }
            b'0'..=b'9' => read_number(rest, &mut source.tokens)?,
            b'.' if rest.as_bytes().get(1).is_some_and(u8::is_ascii_digit) => {
                read_number(rest, &mut source.tokens)?
            }
            _ => {
                let mut signs = SIGNS.iter().filter(|sign| sign.as_bytes()[0] == first);
                let sign = signs.find(|sign| rest.starts_with(**sign));
                let sign = sign.ok_or("a character that does not belong in a shader")?;
                source.tokens.push(Token::Sign(sign));
                sign.len()
            }
        };
        rest = &rest[length..];
    }
    Ok(source)
}

fn word_length(text: &str) -> usize {
    text.bytes()
        .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
        .count()
}

fn read_directive(line: &str, source: &mut Source) {
    let mut words = line[1..].split_whitespace();
    if words.next() == Some("extension") && words.next() == Some("GL_EXT_draw_buffers") {
        source.draw_buffers = true;
    }
}

fn read_number(text: &str, tokens: &mut Vec<Token>) -> Result<usize, String> {
    let bytes = text.as_bytes();
    let digits = |from: usize| {
        bytes
            .iter()
            .skip(from)
            .take_while(|byte| byte.is_ascii_digit())
            .count()
    };
    let wrong = || {
        format!(
            "a number that cannot be read: {}",
            &text[..word_length(text)]
        )
    };
    let hexadecimal = matches!(bytes, [b'0', b'x' | b'X', ..]);
    let mut length = digits(0);
    if !hexadecimal {
        let whole = length;
        if bytes.get(length) == Some(&b'.') {
            length += 1 + digits(length + 1);
        }
        if matches!(bytes.get(length), Some(b'e' | b'E')) {
            let sign = usize::from(matches!(bytes.get(length + 1), Some(b'+' | b'-')));
            length += 1 + sign + digits(length + 1 + sign);
        }
        let suffixed = matches!(bytes.get(length), Some(b'f' | b'F'));
        if length > whole || suffixed {
            tokens.push(Token::Float(text[..length].parse().map_err(|_| wrong())?));
            return Ok(length + usize::from(suffixed));
        }
    }
    let length = word_length(text);
    let digits = text[..length].trim_end_matches(['u', 'U']);
    let value = if hexadecimal {
        u32::from_str_radix(&digits[2..], 16)
    } else if digits.len() > 1 && digits.starts_with('0') {
        u32::from_str_radix(digits, 8)
    } else {
        digits.parse()
    };
    let value = value.map_err(|_| wrong())?;
    tokens.push(if digits.len() < length {
        Token::Uint(value)
    } else {
        Token::Int(value as i32)
    });
    Ok(length)
}
