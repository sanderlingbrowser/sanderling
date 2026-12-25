/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: reads cookies as browsers do, which put up with more than the `cookie`
//! crate. A date that nobody can read makes a sign-in end with the browser.

use cookie::Cookie;
use time::{Date, Month, OffsetDateTime, Time};

/// Reads the value of `Set-Cookie`, or what a page gives to `document.cookie`.
pub fn parse_cookie(text: &str) -> Option<Cookie<'static>> {
    let pair = text.split(';').next().unwrap_or_default();
    let name = pair.split_once('=').map(|(name, _)| name.trim());
    let mut cookie = match name {
        Some(name) if !name.is_empty() => Cookie::parse(text.to_owned()).ok()?,
        // Without a name it is all value.
        name => {
            let text = text.trim_start();
            let text = match name {
                Some(_) => format!("x{text}"),
                None => format!("x={text}"),
            };
            let mut cookie = Cookie::parse(text).ok()?;
            // Otherwise it would look like one that has a name.
            if cookie.value().is_empty() || cookie.value().contains('=') {
                return None;
            }
            cookie.set_name("");
            cookie
        },
    };
    if cookie.expires_datetime().is_none() {
        let date = text
            .split(';')
            .skip(1)
            .filter_map(|attribute| attribute.split_once('='))
            .find(|(name, _)| name.trim().eq_ignore_ascii_case("expires"));
        if let Some((_, date)) = date {
            cookie.set_expires(parse_date(date));
        }
    }
    Some(cookie)
}

/// <https://www.ietf.org/archive/id/draft-ietf-httpbis-rfc6265bis-20.html#name-dates>
pub fn parse_date(text: &str) -> Option<OffsetDateTime> {
    let is_delimiter =
        |byte: &u8| matches!(byte, 0x09 | 0x20..=0x2F | 0x3B..=0x40 | 0x5B..=0x60 | 0x7B..=0x7E);
    let (mut time, mut day, mut month, mut year) = (None, None, None, None);
    for token in text.as_bytes().split(is_delimiter) {
        if token.is_empty() {
            continue;
        }
        if time.is_none() && let Some(found) = time_in(token) {
            time = Some(found);
        } else if day.is_none() && let Some(found) = number_in(token, 1, 2) {
            day = Some(found);
        } else if month.is_none() && let Some(found) = month_in(token) {
            month = Some(found);
        } else if year.is_none() && let Some(found) = number_in(token, 2, 4) {
            year = Some(found);
        }
    }
    let year = match year? {
        year @ 70..=99 => year + 1900,
        year @ 0..=69 => year + 2000,
        year => year,
    };
    if year < 1601 {
        return None;
    }
    let (hour, minute, second) = time?;
    Some(OffsetDateTime::new_utc(
        Date::from_calendar_date(year as i32, month?, day? as u8).ok()?,
        Time::from_hms(hour, minute, second).ok()?,
    ))
}

/// The digits that the token starts with, if there are neither fewer nor more.
fn number_in(token: &[u8], fewest: usize, most: usize) -> Option<u16> {
    let length = token.iter().take_while(|byte| byte.is_ascii_digit()).count();
    if !(fewest..=most).contains(&length) {
        return None;
    }
    str::from_utf8(&token[..length]).ok()?.parse().ok()
}

fn time_in(token: &[u8]) -> Option<(u8, u8, u8)> {
    let mut parts = token.splitn(3, |byte| *byte == b':');
    let mut whole = || {
        let part = parts.next()?;
        part.iter()
            .all(u8::is_ascii_digit)
            .then(|| number_in(part, 1, 2))?
    };
    let (hour, minute) = (whole()?, whole()?);
    // Anything may follow here.
    let second = number_in(parts.next()?, 1, 2)?;
    Some((hour as u8, minute as u8, second as u8))
}

fn month_in(token: &[u8]) -> Option<Month> {
    const NAMES: [&[u8]; 12] = [
        b"jan", b"feb", b"mar", b"apr", b"may", b"jun", b"jul", b"aug", b"sep", b"oct", b"nov",
        b"dec",
    ];
    let start = token.get(..3)?;
    let place = NAMES.iter().position(|name| start.eq_ignore_ascii_case(name))?;
    Month::try_from(place as u8 + 1).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_as_scripts_write_them() {
        for text in [
            "Wed, 02 Jan 2030 03:04:05 GMT",
            "Wednesday, 02-Jan-30 03:04:05 GMT",
            "Wed Jan 02 2030 03:04:05 GMT+0000 (Coordinated Universal Time)",
            "2 january 2030 3:4:5",
        ] {
            let date = parse_date(text).unwrap_or_else(|| panic!("{text}"));
            assert_eq!(date.unix_timestamp(), 1_893_553_445, "{text}");
        }
        assert_eq!(parse_date("tomorrow"), None);
        assert_eq!(parse_date("31 Feb 2030 03:04:05"), None);
    }

    #[test]
    fn cookies_without_a_name() {
        let cookie = parse_cookie("token; Path=/; Secure").unwrap();
        assert_eq!((cookie.name(), cookie.value()), ("", "token"));
        assert_eq!(cookie.path(), Some("/"));
        assert_eq!(parse_cookie("=token").unwrap().value(), "token");
        assert!(parse_cookie("=a=b").is_none());
        assert!(parse_cookie("").is_none());
        assert!(parse_cookie("; Secure").is_none());
    }

    #[test]
    fn odd_dates_count() {
        let cookie = parse_cookie("a=b; expires=Wed Jan 02 2030 03:04:05 GMT+0000").unwrap();
        assert!(cookie.expires_datetime().is_some());
    }
}
