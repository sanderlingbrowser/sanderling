//! The cookies of the pages that somebody looks at. They are read and changed in the browser's own
//! process, so what pages cannot see is among them: those with `HttpOnly`, and those that are only
//! for frames in the tabs of some site. Private windows have a process of their own, and this only
//! knows the cookies of the process that it runs in.
//!
//! No value may get into an error message, as those are shown and written down elsewhere.

use cookie::time::OffsetDateTime;
use cookie::{Cookie, SameSite};
use net::cookie_access::{self, StoredCookie};
use net_traits::cookie_context::{CookieContext, CookiePartition, FramePlace};
use serde::Deserialize;
use serde_json::{Value, json};
use servo::ServoUrl;

use super::{Answer, Failure};

pub(super) fn answers(method: &str) -> bool {
    matches!(
        method,
        "Network.getCookies"
            | "Network.setCookie"
            | "Network.deleteCookies"
            | "Storage.getCookies"
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Partition {
    top_level_site: String,
    #[serde(default)]
    has_cross_site_ancestor: bool,
}

impl From<Partition> for CookiePartition {
    fn from(partition: Partition) -> Self {
        Self {
            top_level_site: partition.top_level_site,
            has_cross_site_ancestor: partition.has_cross_site_ancestor,
        }
    }
}

/// What to set, or which to delete.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Details {
    name: String,
    #[serde(default)]
    value: String,
    url: Option<String>,
    domain: Option<String>,
    path: Option<String>,
    #[serde(default)]
    secure: bool,
    #[serde(default)]
    http_only: bool,
    same_site: Option<String>,
    /// In seconds. Without it, or with -1, the cookie ends with the browser.
    expires: Option<f64>,
    partition_key: Option<Partition>,
}

/// `pages` are the addresses of the tab's page, which is the first, and of its frames.
pub(super) fn call(method: &str, params: Value, pages: &[String]) -> Answer {
    match method {
        "Network.getCookies" => of_addresses(&params, pages),
        "Storage.getCookies" => Ok(list(&cookie_access::all_cookies(None))),
        "Network.setCookie" => set(details(params)?),
        "Network.deleteCookies" => delete(details(params)?),
        _ => Err(Failure::unknown_method(method)),
    }
}

fn details(params: Value) -> Result<Details, Failure> {
    // The error of `serde_json` can have a value in it.
    serde_json::from_value(params).map_err(|_| Failure::new("Invalid parameters"))
}

fn list(cookies: &[StoredCookie]) -> Value {
    json!({ "cookies": cookies.iter().map(describe).collect::<Vec<_>>() })
}

fn web_address(text: &str) -> Option<ServoUrl> {
    let url = ServoUrl::parse(text).ok()?;
    matches!(url.scheme(), "http" | "https").then_some(url)
}

/// The site of the tab, as cookies for the frames in it name it.
fn site_of(page: &ServoUrl) -> Option<String> {
    let place = FramePlace::of_page(&page.origin(), None);
    let partition = CookieContext::for_place(&place, page).partition?;
    Some(partition.top_level_site)
}

fn of_addresses(params: &Value, pages: &[String]) -> Answer {
    let addresses: Vec<ServoUrl> = match params.get("urls").and_then(Value::as_array) {
        Some(urls) => (urls.iter())
            .map(|url| url.as_str().and_then(web_address))
            .collect::<Option<_>>()
            .ok_or_else(|| Failure::new("Invalid address"))?,
        None => pages.iter().filter_map(|url| web_address(url)).collect(),
    };
    let site = pages.first().and_then(|page| site_of(&web_address(page)?));
    let mut found: Vec<StoredCookie> = Vec::new();
    for (index, address) in addresses.iter().enumerate() {
        if addresses[..index].contains(address) {
            continue;
        }
        for cookie in cookie_access::all_cookies(Some(address)) {
            // Those for the tabs of other sites are not sent from this one.
            let is_for_tab = (cookie.partition.as_ref())
                .is_none_or(|partition| Some(&partition.top_level_site) == site.as_ref());
            if is_for_tab && !found.iter().any(|other| is_same(other, &cookie)) {
                found.push(cookie);
            }
        }
    }
    Ok(list(&found))
}

/// Whether one would take the place of the other.
fn is_same(one: &StoredCookie, other: &StoredCookie) -> bool {
    one.cookie.name() == other.cookie.name()
        && one.cookie.domain() == other.cookie.domain()
        && one.cookie.path() == other.cookie.path()
        && one.partition == other.partition
}

fn set(details: Details) -> Answer {
    let url = match (&details.url, &details.domain) {
        (Some(url), _) => web_address(url),
        (None, Some(domain)) => {
            let scheme = if details.secure { "https" } else { "http" };
            let path = details.path.as_deref().filter(|path| path.starts_with('/'));
            let host = domain.trim_start_matches('.');
            web_address(&format!("{scheme}://{host}{}", path.unwrap_or("/")))
        }
        (None, None) => {
            let text = "At least one of the url and domain needs to be specified";
            return Err(Failure::new(text));
        }
    };
    let url = url.ok_or_else(|| Failure::new("Invalid address"))?;
    let cookie = make(&details)?;
    let partition = details.partition_key.map(CookiePartition::from);
    if !cookie_access::set_in(&url, cookie, partition) {
        return Err(Failure::new(
            "The browser does not accept this cookie for this address",
        ));
    }
    Ok(json!({ "success": true }))
}

fn make(details: &Details) -> Result<Cookie<'static>, Failure> {
    // These would end the cookie's text early, or add something else to it.
    let has_end = |text: &str| text.contains(|c: char| c.is_control() || c == ';');
    let (name, value) = (details.name.trim(), details.value.trim());
    if has_end(name) || name.contains('=') {
        return Err(Failure::new("The name has characters that cookies cannot have"));
    }
    // Without a name, the part before the `=` would be read as one.
    if has_end(value) || name.is_empty() && (value.is_empty() || value.contains('=')) {
        return Err(Failure::new("The value has characters that cookies cannot have"));
    }
    if [&details.domain, &details.path].into_iter().flatten().any(|text| has_end(text)) {
        return Err(Failure::new("Invalid domain or path"));
    }
    if details.path.as_ref().is_some_and(|path| !path.starts_with('/')) {
        return Err(Failure::new("The path has to start with a /"));
    }
    let mut cookie = Cookie::new(name.to_owned(), value.to_owned());
    if let Some(domain) = &details.domain {
        cookie.set_domain(domain.trim_start_matches('.').to_ascii_lowercase());
    }
    if let Some(path) = &details.path {
        cookie.set_path(path.clone());
    }
    // The engine looks for these being there, not for what they say.
    if details.secure {
        cookie.set_secure(true);
    }
    if details.http_only {
        cookie.set_http_only(true);
    }
    if details.partition_key.is_some() {
        cookie.set_partitioned(true);
    }
    match details.same_site.as_deref() {
        Some("None") => cookie.set_same_site(SameSite::None),
        Some("Lax") => cookie.set_same_site(SameSite::Lax),
        Some("Strict") => cookie.set_same_site(SameSite::Strict),
        None => {}
        Some(_) => return Err(Failure::new("Invalid value for sameSite")),
    }
    if let Some(end) = details.expires.filter(|end| *end != -1.) {
        // Up to the year 8307. The engine shortens it further.
        let end = OffsetDateTime::from_unix_timestamp(end.clamp(0., 200_000_000_000.) as i64);
        cookie.set_expires(end.map_err(|_| Failure::new("Invalid value for expires"))?);
    }
    Ok(cookie)
}

fn delete(details: Details) -> Answer {
    let url = match &details.url {
        Some(url) => Some(web_address(url).ok_or_else(|| Failure::new("Invalid address"))?),
        None if details.domain.is_none() => {
            let text = "At least one of the url and domain needs to be specified";
            return Err(Failure::new(text));
        }
        None => None,
    };
    let domain = (details.domain.as_ref())
        .map(|domain| domain.trim_start_matches('.').to_ascii_lowercase());
    let wanted = details.partition_key.map(CookiePartition::from);
    cookie_access::remove_all(url.as_ref(), |cookie, partition| {
        cookie.name() == details.name
            && domain.as_deref().is_none_or(|domain| cookie.domain() == Some(domain))
            && (details.path.as_deref()).is_none_or(|path| cookie.path() == Some(path))
            && partition == wanted.as_ref()
    });
    Ok(json!({}))
}

/// As `Network.Cookie`.
fn describe(stored: &StoredCookie) -> Value {
    let cookie = &stored.cookie;
    let host = cookie.domain().unwrap_or_default();
    let is_secure = cookie.secure().unwrap_or(false);
    let end = cookie.expires_datetime();
    let mut described = json!({
        "name": cookie.name(),
        "value": cookie.value(),
        "domain": if stored.host_only { host.to_owned() } else { format!(".{host}") },
        "path": cookie.path().unwrap_or("/"),
        "expires": end.map_or(-1., |end| end.unix_timestamp_nanos() as f64 / 1e9),
        "size": cookie.name().len() + cookie.value().len(),
        "httpOnly": cookie.http_only().unwrap_or(false),
        "secure": is_secure,
        "session": end.is_none(),
        "priority": "Medium",
        "sourceScheme": if is_secure { "Secure" } else { "Unset" },
        "sourcePort": -1,
    });
    let same_site = match cookie.same_site() {
        Some(SameSite::None) => Some("None"),
        Some(SameSite::Lax) => Some("Lax"),
        Some(SameSite::Strict) => Some("Strict"),
        None => None,
    };
    if let Some(same_site) = same_site {
        described["sameSite"] = same_site.into();
    }
    if let Some(partition) = &stored.partition {
        described["partitionKey"] = json!({
            "topLevelSite": partition.top_level_site,
            "hasCrossSiteAncestor": partition.has_cross_site_ancestor,
        });
    }
    described
}

#[cfg(test)]
mod tests {
    use super::*;

    fn made(params: Value) -> Result<Cookie<'static>, Failure> {
        make(&details(params)?)
    }

    #[test]
    fn makes_cookies() {
        let cookie = made(json!({
            "name": "a", "value": "1=2", "domain": ".Example.com", "path": "/x", "secure": true,
            "httpOnly": true, "sameSite": "None", "expires": 1e300,
        }));
        let cookie = cookie.unwrap();
        assert_eq!((cookie.name(), cookie.value()), ("a", "1=2"));
        assert_eq!((cookie.domain(), cookie.path()), (Some("example.com"), Some("/x")));
        assert_eq!((cookie.secure(), cookie.http_only()), (Some(true), Some(true)));
        assert_eq!(cookie.same_site(), Some(SameSite::None));
        assert!(cookie.expires_datetime().is_some());
        let plain = made(json!({ "name": "a", "expires": -1 })).unwrap();
        assert!(plain.expires_datetime().is_none() && plain.secure().is_none());
    }

    #[test]
    fn refuses_what_would_change_the_cookie_and_does_not_repeat_it() {
        for params in [
            json!({ "name": "a=b", "value": "secret" }),
            json!({ "name": "a", "value": "secret; Secure" }),
            json!({ "name": "a", "value": "secret\n" , "path": "/;secret" }),
            json!({ "name": "", "value": "secret=1" }),
            json!({ "name": "a", "value": "secret", "path": "secret" }),
            json!({ "name": "a", "value": "secret", "domain": "a;secret" }),
            json!({ "name": "a", "value": { "secret": 1 } }),
            json!({ "name": "a", "value": "", "sameSite": "secret" }),
        ] {
            let error = made(params.clone()).expect_err(&params.to_string());
            assert!(!error.message.contains("secret"), "{}", error.message);
        }
    }

    #[test]
    fn describes_cookies() {
        let mut cookie = Cookie::new("ä", "12");
        cookie.set_domain("example.com");
        cookie.set_path("/");
        let partition = CookiePartition {
            top_level_site: "https://top.test".into(),
            has_cross_site_ancestor: true,
        };
        let stored = StoredCookie { cookie, host_only: false, partition: Some(partition) };
        let described = describe(&stored);
        assert_eq!(described["domain"], ".example.com");
        assert_eq!(described["size"], 4);
        assert_eq!(described["expires"], -1.);
        assert_eq!(described["session"], true);
        assert_eq!(described["partitionKey"]["topLevelSite"], "https://top.test");
        assert!(described.get("sameSite").is_none());
    }

    #[test]
    fn names_the_site_of_a_tab() {
        let site = |address: &str| site_of(&web_address(address).unwrap()).unwrap();
        assert_eq!(site("https://www.example.com/a"), "https://example.com");
        assert_eq!(site("http://localhost:8000/"), "http://localhost");
        assert!(web_address("file:///etc/passwd").is_none());
    }
}
