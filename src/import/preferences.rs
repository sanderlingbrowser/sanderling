//! Reads the settings of the other browser that Sanderling has too.

use std::path::PathBuf;

use serde_json::Value;
use url::Url;

use crate::address::WORDS;
use crate::settings::Settings;

/// `session.restore_on_startup` when certain pages open at the start.
const OPEN_PAGES: u64 = 4;
const MOST_START_PAGES: usize = 20;
const GOOGLE: &str = "https://www.google.com/search?q={searchTerms}";

/// Some settings are in the file `Preferences` on one system and in `Secure Preferences` on
/// another.
pub fn settings(preferences: &Value, secure: &Value, has_google: bool) -> Settings {
    let find = |path: &str| {
        [secure, preferences]
            .into_iter()
            .find_map(|file| file.pointer(path))
    };
    let engine = [
        "/default_search_provider_data/mirrored_template_url_data",
        "/default_search_provider_data/template_url_data",
    ]
    .into_iter()
    .find_map(find);
    let search = match engine {
        Some(engine) => search(engine),
        None => has_google.then(|| GOOGLE.to_owned()),
    };

    let opens_pages =
        find("/session/restore_on_startup").and_then(Value::as_u64) == Some(OPEN_PAGES);
    let start_pages = find("/session/startup_urls")
        .and_then(Value::as_array)
        .filter(|_| opens_pages)
        .into_iter()
        .flatten()
        .filter_map(|url| Url::parse(url.as_str()?).ok())
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .take(MOST_START_PAGES)
        .collect();

    let downloads = find("/download/default_directory")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .filter(|folder| folder.is_absolute() && folder.is_dir());

    // Each step is 20 percent. "x" is for normal windows.
    let zoom = find("/partition/default_zoom_level/x")
        .and_then(Value::as_f64)
        .map(|level| (1.2_f64.powf(level) * 100.0).round() as f32 / 100.0)
        .filter(|zoom| (0.25..=5.0).contains(zoom) && *zoom != 1.0);

    Settings {
        search,
        start_pages,
        downloads,
        zoom,
        ..Settings::default()
    }
}

/// Turns the address of a search engine into one with only the words left to fill in.
fn search(engine: &Value) -> Option<String> {
    let is_sent_otherwise = engine["search_url_post_params"]
        .as_str()
        .is_some_and(|params| !params.is_empty());
    let template = engine["url"].as_str()?;
    if is_sent_otherwise || !template.contains(WORDS) {
        return None;
    }
    let template = template.replace("{google:baseURL}", "https://www.google.com/");
    // What is left in braces tells the search engine about the other browser.
    let mut address = String::new();
    let mut rest = template.as_str();
    while let Some((before, after)) = rest.split_once('{') {
        let (name, after) = after.split_once('}')?;
        address.push_str(before);
        match name {
            "searchTerms" => address.push_str(WORDS),
            "inputEncoding" | "outputEncoding" => address.push_str("UTF-8"),
            _ => {}
        }
        rest = after;
    }
    address.push_str(rest);
    if let Some((page, query)) = address.split_once('?') {
        let parts: Vec<_> = query
            .split('&')
            .filter(|part| !part.is_empty() && !part.starts_with("sourceid="))
            .collect();
        address = format!("{page}?{}", parts.join("&"));
    }
    let url = Url::parse(&address.replace(WORDS, "words")).ok()?;
    // The words must not decide which site they are sent to.
    let host = url.host_str()?;
    let is_fixed = !address[..address.find("://")? + 3 + host.len()].contains(WORDS);
    (matches!(url.scheme(), "http" | "https") && is_fixed).then_some(address)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn search_engines() {
        let search = |url: &str| search(&json!({"url": url}));
        assert_eq!(
            search(
                "{google:baseURL}search?q={searchTerms}&{google:RLZ}{google:assistedQueryStats}\
                 sourceid=chrome&ie={inputEncoding}"
            )
            .unwrap(),
            "https://www.google.com/search?q={searchTerms}&ie=UTF-8"
        );
        assert_eq!(
            search("https://duckduckgo.com/?q={searchTerms}&t=brave").unwrap(),
            "https://duckduckgo.com/?q={searchTerms}&t=brave"
        );
        assert_eq!(search("https://a.example/"), None);
        assert_eq!(search("javascript:{searchTerms}"), None);
        assert_eq!(search("https://{searchTerms}.example/"), None);
    }

    #[test]
    fn reading_settings() {
        let folder = std::env::temp_dir();
        let preferences = json!({
            "session": {
                "restore_on_startup": 4,
                "startup_urls": ["https://a.example/", "chrome://settings/", "nothing"],
            },
            "download": {"default_directory": folder},
            "partition": {"default_zoom_level": {"x": 1.223_901_085_741_545_5}},
        });
        let secure = json!({"default_search_provider_data": {
            "template_url_data": {"url": "https://s.example/{searchTerms}"},
        }});
        let found = settings(&preferences, &secure, true);
        assert_eq!(
            found,
            Settings {
                search: Some("https://s.example/{searchTerms}".into()),
                start_pages: vec![Url::parse("https://a.example/").unwrap()],
                downloads: Some(folder),
                zoom: Some(1.25),
                ..Settings::default()
            }
        );

        let nothing = settings(&json!({}), &json!({}), false);
        assert_eq!(nothing, Settings::default());
        let chrome = settings(&json!({}), &json!({}), true);
        assert_eq!(chrome.search.as_deref(), Some(GOOGLE));
        // The pages count only if they are to open.
        let other =
            json!({"session": {"restore_on_startup": 1, "startup_urls": ["https://a.example/"]}});
        assert_eq!(settings(&other, &json!({}), false).start_pages, []);
    }
}
