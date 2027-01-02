//! Turns what someone types in the address bar into an address to open.

use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::{PoisonError, RwLock};

use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use url::{Host, Position, Url};

use sanderling::local_network::is_local;

/// What stands for the words in the address of a search.
pub const WORDS: &str = "{searchTerms}";
const BRAVE_SEARCH: &str = "https://search.brave.com/search?q={searchTerms}";

/// The search engines to choose from. The first is what None stands for in the settings.
pub const SEARCH_ENGINES: [(&str, Option<&str>); 6] = [
    ("Brave Search", None),
    (
        "DuckDuckGo",
        Some("https://duckduckgo.com/?q={searchTerms}"),
    ),
    (
        "Google",
        Some("https://www.google.com/search?q={searchTerms}"),
    ),
    ("Bing", Some("https://www.bing.com/search?q={searchTerms}")),
    (
        "Ecosia",
        Some("https://www.ecosia.org/search?q={searchTerms}"),
    ),
    (
        "Startpage",
        Some("https://www.startpage.com/sp/search?query={searchTerms}"),
    ),
];
/// Servers refuse addresses that are much longer than what this many letters can become.
const LONGEST_SELECTION: usize = 500;
/// Takes the address of a picture.
const GOOGLE_LENS: &str = "https://lens.google.com/uploadbyurl?url=";

/// The address of a search with the user's search engine. None is Brave Search.
static SEARCH: RwLock<Option<String>> = RwLock::new(None);

/// Changes the search engine. Without `WORDS` in it, an address is not one of a search.
pub fn set_search(address: Option<String>) {
    let address = address.filter(|address| address.contains(WORDS));
    *SEARCH.write().unwrap_or_else(PoisonError::into_inner) = address;
}

/// Reads an address the way people type them, so `brave.com` means `https://brave.com/`.
/// Anything that does not look like an address becomes a web search.
pub fn parse(typed: &str) -> Option<Url> {
    as_address(typed).or_else(|| search_for(typed))
}

fn as_address(typed: &str) -> Option<Url> {
    let typed = typed.trim();
    if Path::new(typed).is_absolute()
        && let Ok(url) = Url::from_file_path(typed)
    {
        return Some(url);
    }
    if let Ok(url) = Url::parse(typed) {
        let is_address = match url.scheme() {
            "http" | "https" | "file" | "chrome-extension" | "sanderling" => typed.contains("://"),
            "about" | "data" => true,
            // For another app. A search would send what is in it to the search engine.
            "mailto" => url.path().contains('@'),
            _ if servo::leads_outside(&url) => typed.contains("://"),
            // Such as `localhost:8000`, whose scheme is `localhost`.
            _ => false,
        };
        if is_address {
            return Some(url);
        }
    }
    without_scheme(typed)
}

/// The address that another program wants to have opened: a website, or a file by its path. Nothing
/// that belongs to the browser or its extensions.
pub fn from_outside(text: &str) -> Option<Url> {
    let url = as_address(text)?;
    matches!(url.scheme(), "http" | "https" | "file").then_some(url)
}

/// Such as `brave.com/about`, `localhost:8000` or `192.168.0.1`.
fn without_scheme(typed: &str) -> Option<Url> {
    if typed.contains(char::is_whitespace) {
        return None;
    }
    let mut url = Url::parse(&format!("https://{typed}")).ok()?;
    if !url.username().is_empty() {
        // More likely an email address.
        return None;
    }
    let is_local = match url.host()? {
        Host::Domain(domain) if domain == "localhost" || domain.ends_with(".localhost") => true,
        Host::Domain(domain) => {
            if !domain.contains('.') && url.port().is_none() {
                return None;
            }
            false
        }
        // `3.5` parses as an address too.
        Host::Ipv4(address) => {
            let host = typed.split(['/', ':', '?', '#']).next()?;
            host.parse::<Ipv4Addr>().ok()?;
            address.is_loopback()
        }
        Host::Ipv6(address) => address.is_loopback(),
    };
    if is_local {
        // Servers on this computer rarely have a certificate.
        url.set_scheme("http").ok()?;
    }
    Some(url)
}

/// The search that what someone types would open, if it would open one.
pub fn search_for(typed: &str) -> Option<Url> {
    let typed = typed.trim();
    if typed.is_empty() || as_address(typed).is_some() {
        return None;
    }
    search(typed)
}

/// The search for these words, whatever they look like.
pub fn search(words: &str) -> Option<Url> {
    let engine = SEARCH.read().unwrap_or_else(PoisonError::into_inner);
    let words = utf8_percent_encode(words, NON_ALPHANUMERIC).to_string();
    Url::parse(
        &engine
            .as_deref()
            .unwrap_or(BRAVE_SEARCH)
            .replace(WORDS, &words),
    )
    .ok()
}

/// The search for text that is selected on a page, and what that text looks like on one line.
pub fn search_for_selection(text: &str) -> Option<(Url, String)> {
    // More than enough, since a page can select all of itself.
    let text: String = text.chars().take(20 * LONGEST_SELECTION).collect();
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let words: String = line.chars().take(LONGEST_SELECTION).collect();
    if words.is_empty() {
        return None;
    }
    Some((search(&words)?, words))
}

/// What the user's search engine is called, or its site if it is none of ours.
pub fn search_name() -> String {
    let host = search("a")
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_default();
    let is_it = |engine: &Option<&str>| {
        let url = Url::parse(engine.unwrap_or(BRAVE_SEARCH)).ok();
        url.is_some_and(|url| url.host_str() == Some(host.as_str()))
    };
    let ours = SEARCH_ENGINES.iter().find(|(_, engine)| is_it(engine));
    ours.map_or(host.clone(), |(name, _)| (*name).to_owned())
}

/// The search for a picture with Google Lens, whatever the search engine is: the others have none
/// that takes an address, or send it to their front page, as Bing does (2027-01-01). None if Google
/// could not get the picture, which it fetches itself.
pub fn search_for_picture(picture: &Url) -> Option<Url> {
    let is_reachable = match picture.host()? {
        Host::Domain(host) => {
            let host = host.trim_end_matches('.');
            let ending = host.rsplit('.').next().unwrap_or_default();
            host.contains('.')
                && !matches!(ending, "localhost" | "local" | "internal" | "test")
                && !host.ends_with(".home.arpa")
        }
        Host::Ipv4(address) => !is_local(address.into()),
        Host::Ipv6(address) => !is_local(address.into()),
    };
    let has_password = !picture.username().is_empty() || picture.password().is_some();
    if !is_reachable || has_password || !matches!(picture.scheme(), "http" | "https") {
        return None;
    }
    let mut picture = picture.clone();
    picture.set_fragment(None);
    let picture = utf8_percent_encode(picture.as_str(), NON_ALPHANUMERIC).to_string();
    Url::parse(&format!("{GOOGLE_LENS}{picture}")).ok()
}

/// How a list shows an address, with the letters of all languages. What has a meaning in an address,
/// cannot be seen or turns the direction of the text stays encoded.
pub fn readable(url: &Url) -> String {
    decode_letters(&short(url))
}

/// An address for the clipboard, with the letters of all languages. It leads to the same page.
///
/// The host stays as it is, because letters that look alike would make it look like another one.
pub fn for_copying(url: &Url) -> String {
    let address = url.as_str();
    if !matches!(url.scheme(), "http" | "https" | "ftp" | "file") {
        return address.to_owned();
    }
    let (start, rest) = address.split_at(url[..Position::BeforePath].len());
    let readable = format!("{start}{}", decode_letters(rest));
    // To be sure that whoever opens it comes to the same page.
    match Url::parse(&readable) {
        Ok(same) if same.as_str().eq_ignore_ascii_case(address) => readable,
        _ => address.to_owned(),
    }
}

/// Does the same for text that may be a whole address.
pub fn text_for_copying(text: &str) -> String {
    match Url::parse(text) {
        // What someone is still typing can differ from what it would open.
        Ok(url) if url.as_str() == text => for_copying(&url),
        _ => text.to_owned(),
    }
}

/// Puts letters in place of codes such as `%C3%A9`, except for those of ASCII, which may have a
/// meaning in an address, and those that cannot be seen.
fn decode_letters(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = String::with_capacity(text.len());
    let mut at = 0;
    while at < bytes.len() {
        // The codes in a row, since a letter takes up to four of them.
        let mut run = Vec::new();
        let start = at;
        while let Some(byte) = bytes.get(at..at + 3).and_then(code) {
            run.push(byte);
            at += 3;
        }
        if run.is_empty() {
            let next = text[at..].find('%').filter(|next| *next > 0);
            let end = next.map_or_else(
                || {
                    if bytes[at] == b'%' {
                        at + 1
                    } else {
                        text.len()
                    }
                },
                |next| at + next,
            );
            decoded.push_str(&text[at..end]);
            at = end;
            continue;
        }
        let mut place = start;
        for chunk in run.utf8_chunks() {
            for letter in chunk.valid().chars() {
                let end = place + 3 * letter.len_utf8();
                if is_readable(letter) {
                    decoded.push(letter);
                } else {
                    decoded.push_str(&text[place..end]);
                }
                place = end;
            }
            let end = place + 3 * chunk.invalid().len();
            decoded.push_str(&text[place..end]);
            place = end;
        }
    }
    decoded
}

/// The byte that a code such as `%C3` stands for.
fn code(text: &[u8]) -> Option<u8> {
    let [b'%', high, low] = *text else {
        return None;
    };
    let digit = |digit: u8| char::from(digit).to_digit(16);
    u8::try_from(digit(high)? * 16 + digit(low)?).ok()
}

/// Whether a letter can stand in an address without hiding or ending it.
fn is_readable(letter: char) -> bool {
    let is_hidden = matches!(letter,
        '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
        | '\u{180b}'..='\u{180f}' | '\u{2000}'..='\u{206f}' | '\u{2800}' | '\u{3164}'
        // For private use, and choosing between shapes of a letter.
        | '\u{e000}'..='\u{f8ff}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}'
        | '\u{fff0}'..='\u{ffff}' | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}'
        | '\u{e0000}'..);
    !letter.is_ascii() && !letter.is_control() && !letter.is_whitespace() && !is_hidden
}

/// How the address bar shows an address while no one is editing it.
pub fn short(url: &Url) -> String {
    let mut url = url.clone();
    // `https://brave.com@example.com/` would look like another site than it is.
    let _ = url.set_username("");
    let _ = url.set_password(None);
    let address = url.as_str();
    let short = address.strip_prefix("https://").unwrap_or(address);
    let is_front_page = url.path() == "/" && url.query().is_none() && url.fragment().is_none();
    match short.strip_suffix('/') {
        Some(shorter) if is_front_page => shorter,
        _ => short,
    }
    .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        let parsed = |typed| parse(typed).unwrap().to_string();
        assert_eq!(parsed("brave.com"), "https://brave.com/");
        assert_eq!(parsed(" http://brave.com/a "), "http://brave.com/a");
        assert_eq!(parsed("localhost:8000"), "http://localhost:8000/");
        assert_eq!(parsed("127.0.0.1:81/a"), "http://127.0.0.1:81/a");
        assert_eq!(parsed("printer:631"), "https://printer:631/");
        assert_eq!(parsed("192.168.0.1"), "https://192.168.0.1/");
        assert_eq!(parsed("about:blank"), "about:blank");
        assert_eq!(
            parsed("some-app://sign-in?code=1"),
            "some-app://sign-in?code=1"
        );
        assert_eq!(parsed("mailto:me@example.com"), "mailto:me@example.com");
        assert_eq!(from_outside("some-app://sign-in?code=1"), None);
        assert_eq!(parse("  "), None);
    }

    #[test]
    fn searches() {
        let searched = |typed| {
            let url = parse(typed).unwrap();
            assert_eq!(url.host_str(), Some("search.brave.com"), "{url}");
            assert!(search_for(typed).is_some());
            url.query_pairs().next().unwrap().1.into_owned()
        };
        for typed in [
            "rust",
            "rust browser",
            "what is brave.com",
            "3.5",
            "me@brave.com",
            "javascript:alert(1)",
            "a&b=c",
            "c++: why",
        ] {
            assert_eq!(searched(typed), typed);
        }
    }

    /// All in one test, because there is only one search engine.
    #[test]
    fn searches_from_a_page() {
        let picture = |address| search_for_picture(&Url::parse(address).unwrap());
        let (url, words) = search_for_selection(" cats &\n\t dogs ").unwrap();
        assert_eq!(words, "cats & dogs");
        assert_eq!(
            url.as_str(),
            "https://search.brave.com/search?q=cats%20%26%20dogs"
        );
        // Not opened, although it is an address.
        let (url, _) = search_for_selection("example.com").unwrap();
        assert_eq!(url.host_str(), Some("search.brave.com"));
        assert_eq!(search_for_selection(" \n "), None);
        let (_, words) = search_for_selection(&"é".repeat(9999)).unwrap();
        assert_eq!(words.chars().count(), LONGEST_SELECTION);

        assert_eq!(search_name(), "Brave Search");
        let url = picture("https://example.com/a.png?b=1&c=2#d").unwrap();
        let sent = url.query_pairs().next().unwrap().1.into_owned();
        assert_eq!(sent, "https://example.com/a.png?b=1&c=2");
        for hidden in [
            "data:image/png;base64,AAAA",
            "blob:https://example.com/1",
            "file:///a.png",
            "chrome-extension://abc/a.png",
            "http://localhost:8000/a.png",
            "http://127.0.0.1/a.png",
            "http://192.168.1.1/a.png",
            "http://[::1]/a.png",
            "http://nas/a.png",
            "http://printer.local/a.png",
            "https://me:secret@example.com/a.png",
        ] {
            assert_eq!(picture(hidden), None, "{hidden}");
        }
    }

    #[test]
    fn listed_addresses() {
        let listed = |address: &str| readable(&Url::parse(address).unwrap());
        for (address, shown) in [
            ("https://example.com/", "example.com"),
            (
                "https://ru.wikipedia.org/wiki/Москва",
                "ru.wikipedia.org/wiki/Москва",
            ),
            (
                "https://ja.wikipedia.org/wiki/日本語?a=東京",
                "ja.wikipedia.org/wiki/日本語?a=東京",
            ),
            (
                "http://example.com/Größe#Maße",
                "http://example.com/Größe#Maße",
            ),
            // The first letter of this host is Cyrillic.
            ("https://аpple.com/é", "xn--pple-43d.com/é"),
            ("https://brave.com@example.com/é", "example.com/é"),
        ] {
            assert_eq!(listed(address), shown);
        }
        // Direction, hidden letters, spaces, what divides an address, and broken codes.
        for rest in [
            "%E2%80%AEelpmaxe.knab%E2%80%AC/login",
            "a%E2%80%8Bb",
            "%E2%81%A6bank.example%E2%81%A9/login",
            "%2F%2Fbank.example%2Flogin%3Fcontinue%3D1%23a",
            "a%20%20%C2%A0%E3%80%80b",
            "%25E2%2580%25AE",
            "%0A%00%E9%FF",
        ] {
            let address = format!("https://some.example/{rest}");
            assert_eq!(listed(&address), format!("some.example/{rest}"));
        }
    }

    #[test]
    fn copied_addresses() {
        let copied = |address| for_copying(&Url::parse(address).unwrap());
        for readable in [
            "https://de.wikipedia.org/wiki/Größe#Maße",
            "https://ja.wikipedia.org/wiki/日本語?a=東京&b=1",
            "https://hi.wikipedia.org/wiki/हिन्दी",
            "https://example.com/🦀",
        ] {
            let url = Url::parse(readable).unwrap();
            assert!(url.as_str().contains('%'));
            assert_eq!(for_copying(&url), readable);
            assert_eq!(text_for_copying(url.as_str()), readable);
        }
        // Nothing but letters changes: ASCII, broken codes, spaces, and what cannot be seen or
        // turns the direction of the text.
        for address in [
            "https://example.com/a%2Fb%20c%25?d=%26%23",
            "https://example.com/%E9%FF%C3",
            "https://example.com/100%",
            "https://example.com/a%E3%80%80b%C2%A0c",
            "https://example.com/%E2%80%AEfdp.exe%E2%80%8B",
            "mailto:%C3%A9@example.com",
        ] {
            assert_eq!(copied(address), address);
        }
        assert_eq!(
            copied("https://example.com/%c3%a9%2f%E9x%C3%A9"),
            "https://example.com/é%2f%E9xé"
        );
        // The first letter of this host is Cyrillic.
        assert_eq!(copied("https://аpple.com/é"), "https://xn--pple-43d.com/é");
        assert_eq!(text_for_copying("caf%C3%A9"), "caf%C3%A9");
        assert_eq!(text_for_copying(""), "");
    }

    #[test]
    fn short_addresses() {
        let short = |address| short(&Url::parse(address).unwrap());
        assert_eq!(short("https://brave.com/"), "brave.com");
        assert_eq!(short("https://brave.com/a/"), "brave.com/a/");
        assert_eq!(short("http://brave.com/"), "http://brave.com");
        assert_eq!(short("https://brave.com/?a=/"), "brave.com/?a=/");
        assert_eq!(short("https://brave.com:a@example.com/"), "example.com");
        assert_eq!(short("about:blank"), "about:blank");
    }
}
