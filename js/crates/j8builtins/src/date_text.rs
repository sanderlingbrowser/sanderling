//! Reads dates written as text. The standard describes one form, `2020-01-02T03:04:05.678Z`; everything else is up to the engine, and pages are written for
//! what Chromium reads: `2020-01-02 03:04`, `1/2/2020`, `Jan 2, 2020 3:04 PM EST` and many more.
//!
//! The standard form is tried first. Where a text leaves it, the loose rules go on from there with what was read so far: numbers before `:` are times,
//! other numbers are parts of the day, words are months, time zones or `PM`, and what stands in parentheses is skipped.

/// A date as it was written, not yet a point in time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Written {
    pub year: i64,
    /// 1 to 12.
    pub month: i64,
    pub day: i64,
    /// Hours, minutes, seconds, milliseconds.
    pub time: [i64; 4],
    /// Minutes east of Greenwich; none for local time.
    pub offset: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Token {
    /// A number and how many digits it was written with.
    Number(i64, usize),
    Symbol(u8),
    Space,
    Month(i64),
    /// `AM` or `PM`: the hours to add.
    Half(i64),
    /// A time zone's name: hours east of Greenwich.
    Zone(i64),
    /// The `T` between day and time.
    Separator,
    Word,
    Other,
    End,
}

const MONTHS: [&[u8; 3]; 12] = [b"jan", b"feb", b"mar", b"apr", b"may", b"jun", b"jul", b"aug", b"sep", b"oct", b"nov", b"dec"];

const ZONES: [(&[u8], i64); 11] =
    [(b"ut", 0), (b"utc", 0), (b"gmt", 0), (b"cdt", -5), (b"cst", -6), (b"edt", -4), (b"est", -5), (b"mdt", -6), (b"mst", -7), (b"pdt", -7), (b"pst", -8)];

/// Digits that count; a longer number is read, but what follows does not change it.
const DIGITS: usize = 9;

struct Tokens<'t> {
    text: &'t [u8],
    at: usize,
    next: Token,
    /// The next token is the letter Z alone.
    next_z: bool,
}

impl<'t> Tokens<'t> {
    fn new(text: &'t str) -> Self {
        let mut t = Self { text: text.as_bytes(), at: 0, next: Token::End, next_z: false };
        t.next = t.scan();
        t
    }

    fn take(&mut self) -> Token {
        let next = self.scan();
        core::mem::replace(&mut self.next, next)
    }

    fn skip(&mut self, symbol: u8) -> bool {
        let is = self.next == Token::Symbol(symbol);
        if is {
            self.take();
        }
        is
    }

    /// The next token's number, if it has exactly `digits` digits.
    fn fixed(&self, digits: usize) -> Option<i64> {
        match self.next {
            Token::Number(n, d) if d == digits => Some(n),
            _ => None,
        }
    }

    /// Takes a number of two digits that lies in `range`.
    fn two(&mut self, range: core::ops::RangeInclusive<i64>) -> Option<i64> {
        let n = self.fixed(2).filter(|n| range.contains(n))?;
        self.take();
        Some(n)
    }

    fn while_(&mut self, belongs: impl Fn(u8) -> bool) -> &'t [u8] {
        let from = self.at;
        while self.text.get(self.at).is_some_and(|&b| belongs(b)) {
            self.at += 1;
        }
        &self.text[from..self.at]
    }

    /// The length of the white space at the place read, which can take several bytes.
    fn space(&self) -> usize {
        match self.text[self.at..] {
            [b' ' | b'\t' | b'\n' | b'\r' | 0xb | 0xc, ..] => 1,
            [0xc2, 0xa0, ..] => 2,
            [0xe2, 0x80, 0x80..=0x8a | 0xa8 | 0xa9 | 0xaf, ..] | [0xe3, 0x80, 0x80, ..] | [0xe1, 0x9a, 0x80, ..] | [0xe2, 0x81, 0x9f, ..] | [0xef, 0xbb, 0xbf, ..] => 3,
            _ => 0,
        }
    }

    fn scan(&mut self) -> Token {
        self.next_z = false;
        let Some(&b) = self.text.get(self.at) else { return Token::End };
        if b.is_ascii_digit() {
            let digits = self.while_(|b| b.is_ascii_digit());
            let first = digits.iter().position(|&d| d != b'0').unwrap_or(digits.len());
            let n = digits[first..].iter().take(DIGITS).fold(0, |n, &d| n * 10 + i64::from(d - b'0'));
            return Token::Number(n, digits.len());
        }
        let space = self.space();
        if space > 0 {
            while self.at < self.text.len() && self.space() > 0 {
                self.at += self.space();
            }
            return Token::Space;
        }
        if b.is_ascii_alphabetic() || !b.is_ascii() {
            return self.word();
        }
        self.at += 1;
        match b {
            b':' | b'-' | b'+' | b'.' | b')' => Token::Symbol(b),
            b'(' => {
                let mut open = 1;
                while open > 0 && self.at < self.text.len() {
                    match self.text[self.at] {
                        b'(' => open += 1,
                        b')' => open -= 1,
                        _ => {}
                    }
                    self.at += 1;
                }
                Token::Other
            }
            _ => Token::Other,
        }
    }

    fn word(&mut self) -> Token {
        let from = self.at;
        while self.text.get(self.at).is_some_and(|b| b.is_ascii_alphabetic() || !b.is_ascii()) && self.space() == 0 {
            self.at += 1;
        }
        let word = &self.text[from..self.at];
        if let Some(m) = MONTHS.iter().zip(1..).find_map(|(name, m)| word.get(..3).is_some_and(|w| w.eq_ignore_ascii_case(*name)).then_some(m)) {
            return Token::Month(m);
        }
        if let Some(&(_, hours)) = ZONES.iter().find(|(name, _)| word.eq_ignore_ascii_case(name)) {
            return Token::Zone(hours);
        }
        match word {
            [b'z' | b'Z'] => {
                self.next_z = true;
                Token::Zone(0)
            }
            [b't' | b'T'] => Token::Separator,
            [b'a' | b'A', b'm' | b'M'] => Token::Half(0),
            [b'p' | b'P', b'm' | b'M'] => Token::Half(12),
            _ => Token::Word,
        }
    }
}

/// The offset from Greenwich, read in up to three pieces.
#[derive(Default)]
struct Zone {
    sign: Option<i64>,
    hour: Option<i64>,
    minute: Option<i64>,
}

impl Zone {
    fn set(&mut self, hours: i64) {
        *self = Self { sign: Some(if hours < 0 { -1 } else { 1 }), hour: Some(hours.abs()), minute: Some(0) };
    }

    fn is_empty(&self) -> bool {
        self.hour.is_none()
    }

    fn is_greenwich(&self) -> bool {
        self.hour == Some(0) && self.minute == Some(0)
    }

    /// `n` can be the minutes after `+01:`.
    fn expects(&self, n: i64) -> bool {
        self.hour.is_some() && self.minute.is_none() && (0..60).contains(&n)
    }

    fn offset(&self) -> Option<i64> {
        self.sign.map(|sign| sign * (self.hour.unwrap_or(0) * 60 + self.minute.unwrap_or(0)))
    }
}

/// The numbers of the time or of the day, in the order they were written.
struct Parts<const N: usize> {
    values: [i64; N],
    count: usize,
}

impl<const N: usize> Parts<N> {
    const fn new() -> Self {
        Self { values: [0; N], count: 0 }
    }

    fn add(&mut self, n: i64) -> Option<()> {
        *self.values.get_mut(self.count)? = n;
        self.count += 1;
        Some(())
    }
}

impl Parts<4> {
    /// `n` can be the next part of a time that was begun.
    fn expects(&self, n: i64) -> bool {
        match self.count {
            1 | 2 => (0..60).contains(&n),
            3 => (0..1000).contains(&n),
            _ => false,
        }
    }

    /// Adds the last part; the ones after it stay zero.
    fn finish(&mut self, n: i64) -> Option<()> {
        self.add(n)?;
        self.count = 4;
        Some(())
    }
}

/// The milliseconds that the digits after a point stand for.
fn milliseconds(n: i64, digits: usize) -> i64 {
    match digits {
        1 => n * 100,
        2 => n * 10,
        _ => (3..digits.min(DIGITS)).fold(n, |n, _| n / 10),
    }
}

struct Reader<'t> {
    tokens: Tokens<'t>,
    day: Parts<3>,
    time: Parts<4>,
    zone: Zone,
    month: Option<i64>,
    half: Option<i64>,
    /// The day was written as the standard says.
    standard: bool,
}

/// What `text` says, or nothing if it is no date.
pub(crate) fn read(text: &str) -> Option<Written> {
    let mut r = Reader { tokens: Tokens::new(text), day: Parts::new(), time: Parts::new(), zone: Zone::default(), month: None, half: None, standard: false };
    let left = r.standard_form()?;
    r.loose_form(left)?;
    r.written()
}

impl Reader<'_> {
    /// Reads the standard form as far as `text` follows it, and returns the first token that does not belong to it. Nothing if the text began a standard
    /// time and got it wrong: such a text is not read by the loose rules.
    fn standard_form(&mut self) -> Option<Token> {
        let t = &mut self.tokens;
        if let Token::Symbol(sign @ (b'+' | b'-')) = t.next {
            let sign_token = t.take();
            let Some(year) = t.fixed(6).filter(|&y| sign == b'+' || y != 0) else { return Some(sign_token) };
            t.take();
            self.day.add(if sign == b'-' { -year } else { year })?;
        } else if let Some(year) = t.fixed(4) {
            t.take();
            self.day.add(year)?;
        } else {
            return Some(t.take());
        }
        for range in [1..=12, 1..=31] {
            if !t.skip(b'-') {
                break;
            }
            let Some(n) = t.two(range) else { return Some(t.take()) };
            self.day.add(n)?;
        }
        if t.next == Token::Separator {
            t.take();
            self.standard_time()?;
        } else if t.next != Token::End {
            return Some(t.take());
        }
        if self.zone.is_empty() && self.time.count == 0 {
            // A day alone is a day in Greenwich; with a time it is local.
            self.zone.set(0);
        }
        self.standard = true;
        Some(Token::End)
    }

    fn standard_time(&mut self) -> Option<()> {
        let t = &mut self.tokens;
        let hour = t.two(0..=24)?;
        self.time.add(hour)?;
        let most = if hour == 24 { 0 } else { 59 };
        if !t.skip(b':') {
            return None;
        }
        self.time.add(t.two(0..=most)?)?;
        if t.skip(b':') {
            self.time.add(t.two(0..=most)?)?;
            if t.skip(b'.') {
                let Token::Number(n, digits) = t.take() else { return None };
                if hour == 24 && n > 0 {
                    return None;
                }
                self.time.add(milliseconds(n, digits))?;
            }
        }
        if t.next_z {
            t.take();
            self.zone.set(0);
        } else if let Token::Symbol(sign @ (b'+' | b'-')) = t.next {
            t.take();
            let (hour, minute) = if let Some(both) = t.fixed(4) {
                t.take();
                (both / 100, both % 100)
            } else {
                let hour = t.two(0..=23)?;
                if !t.skip(b':') {
                    return None;
                }
                (hour, t.two(0..=59)?)
            };
            if hour > 23 || minute > 59 {
                return None;
            }
            self.zone = Zone { sign: Some(if sign == b'-' { -1 } else { 1 }), hour: Some(hour), minute: Some(minute) };
        }
        (t.next == Token::End).then_some(())
    }

    fn loose_form(&mut self, first: Token) -> Option<()> {
        let mut token = first;
        let mut number_seen = self.day.count > 0;
        while token != Token::End {
            match token {
                Token::Number(n, _) => {
                    number_seen = true;
                    self.number(n)?;
                }
                Token::Half(hours) if self.time.count > 0 => self.half = Some(hours),
                Token::Month(m) => {
                    self.month = Some(m);
                    self.tokens.skip(b'-');
                }
                Token::Zone(hours) if number_seen => self.zone.set(hours),
                Token::Half(_) | Token::Zone(_) | Token::Separator | Token::Word => {
                    // Words before the first number, such as the day of the week, say nothing, but have to stand apart from it.
                    if number_seen || matches!(self.tokens.next, Token::Number(..)) {
                        return None;
                    }
                }
                Token::Symbol(sign @ (b'+' | b'-')) if self.zone.is_greenwich() || self.time.count > 0 => {
                    number_seen = true;
                    self.zone_offset(if sign == b'-' { -1 } else { 1 })?;
                }
                Token::Symbol(b'+' | b'-' | b')') if number_seen => return None,
                _ => {}
            }
            token = self.tokens.take();
        }
        Some(())
    }

    fn number(&mut self, n: i64) -> Option<()> {
        let t = &mut self.tokens;
        if t.skip(b':') {
            if t.skip(b':') {
                if self.time.count > 0 {
                    return None;
                }
                self.time.add(n)?;
                return self.time.add(0);
            }
            self.time.add(n)?;
            t.skip(b'.');
            return Some(());
        }
        if t.next == Token::Symbol(b'.') {
            t.take();
            if self.time.expects(n) {
                self.time.add(n)?;
                let Token::Number(ms, digits) = t.take() else { return None };
                return self.time.finish(milliseconds(ms, digits));
            }
        }
        if self.zone.expects(n) {
            self.zone.minute = Some(n);
        } else if self.time.expects(n) {
            self.time.finish(n)?;
            // A time ends here: what may follow is a space or a time zone.
            if !(t.next_z || matches!(t.next, Token::End | Token::Space | Token::Symbol(b'+' | b'-'))) {
                return None;
            }
        } else {
            self.day.add(n)?;
            t.skip(b'-');
        }
        Some(())
    }

    /// `+01:00`, `+0100`, `+01` or `+1`, after the sign.
    fn zone_offset(&mut self, sign: i64) -> Option<()> {
        let t = &mut self.tokens;
        let (n, digits) = match t.next {
            Token::Number(n, digits) => {
                t.take();
                (n, digits)
            }
            _ => (0, 0),
        };
        let (hour, minute) = match (t.next == Token::Symbol(b':'), digits) {
            (true, _) => (n, None),
            (false, 1 | 2) => (n, Some(0)),
            (false, 3 | 4) => (n / 100, Some(n % 100)),
            _ => return None,
        };
        self.zone = Zone { sign: Some(sign), hour: Some(hour), minute };
        Some(())
    }

    fn written(&self) -> Option<Written> {
        if self.day.count == 0 {
            return None;
        }
        // What is missing is 1.
        let mut part = [1; 3];
        part[..self.day.count].copy_from_slice(&self.day.values[..self.day.count]);
        let is_day = |n: i64| (1..=31).contains(&n);
        let (mut year, month, day) = match self.month {
            None if self.standard || !is_day(part[0]) => (part[0], part[1], part[2]),
            None => (part[2], part[0], part[1]),
            Some(m) if is_day(part[0]) => (part[1], m, part[0]),
            Some(m) => (part[0], m, part[1]),
        };
        if !self.standard {
            year += match year {
                0..=49 => 2000,
                50..=99 => 1900,
                _ => 0,
            };
        }
        if !(1..=12).contains(&month) || !is_day(day) {
            return None;
        }
        let mut time = self.time.values;
        if let Some(hours) = self.half {
            if time[0] > 12 {
                return None;
            }
            time[0] = time[0] % 12 + hours;
        }
        let [hour, minute, second, ms] = time;
        let midnight = hour == 24 && [minute, second, ms] == [0; 3];
        if !(midnight || hour < 24 && minute < 60 && second < 60 && ms < 1000) {
            return None;
        }
        Some(Written { year, month, day, time, offset: self.zone.offset() })
    }
}
