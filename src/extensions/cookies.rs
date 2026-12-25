//! `chrome.cookies`, for sites that the extension has permission for.

use std::mem;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use cookie::time::OffsetDateTime;
use cookie::{Cookie, SameSite};
use net::cookie_access::{self, Cause, Change, StoredCookie};
use serde::Deserialize;
use serde_json::{Value, json};
use servo::{EventLoopWaker, ServoUrl};
use url::Url;

use super::manifest::Extension;

/// The one place that cookies are in.
pub const STORE: &str = "0";

/// Changes on their way from the network's threads to the main thread.
#[derive(Default)]
pub struct CookieChanges {
    changes: Mutex<Vec<Change>>,
    waker: Mutex<Option<Arc<dyn EventLoopWaker>>>,
}

impl CookieChanges {
    pub fn watch(self: &Arc<Self>) {
        let changes = Arc::downgrade(self);
        cookie_access::set_watcher(Some(Arc::new(move |change| {
            if let Some(changes) = changes.upgrade() {
                changes.add(change);
            }
        })));
    }

    /// Called on the main thread when there are changes to take.
    pub fn set_waker(&self, waker: Arc<dyn EventLoopWaker>) {
        *lock(&self.waker) = Some(waker);
    }

    fn add(&self, change: Change) {
        let was_empty = {
            let mut changes = lock(&self.changes);
            changes.push(change);
            changes.len() == 1
        };
        if was_empty && let Some(waker) = &*lock(&self.waker) {
            waker.wake();
        }
    }

    pub fn take(&self) -> Vec<Change> {
        mem::take(&mut *lock(&self.changes))
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Details {
    url: Option<String>,
    name: Option<String>,
    value: Option<String>,
    domain: Option<String>,
    path: Option<String>,
    secure: Option<bool>,
    /// Only for finding: whether it ends with the browser.
    session: Option<bool>,
    http_only: Option<bool>,
    same_site: Option<String>,
    /// In seconds.
    expiration_date: Option<f64>,
    store_id: Option<String>,
}

pub fn call(extension: &Extension, name: &str, details: &Value) -> Result<Value, String> {
    if !extension.has_permission("cookies") {
        return Err("The extension does not have the permission for this.".into());
    }
    let details: Details = match details {
        Value::Null => Details::default(),
        details => Deserialize::deserialize(details)
            .map_err(|error| format!("Invalid details: {error}"))?,
    };
    if let Some(store) = &details.store_id
        && store != STORE
    {
        return Err(format!("Invalid cookie store id: \"{store}\"."));
    }
    if name == "getAll" {
        return all(extension, &details);
    }

    let text = details.url.as_deref().ok_or("The url is missing.")?;
    let url = Url::parse(text)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .ok_or_else(|| format!("Invalid url: \"{text}\"."))?;
    if !extension.has_access_to(&url) {
        return Err(format!(
            "No host permissions for cookies at url: \"{url}\"."
        ));
    }
    let url = ServoUrl::from_url(url);
    let cookie_name = details.name.as_deref().unwrap_or_default();
    let find = || {
        let mut cookies = cookie_access::cookies_for(&url).into_iter();
        cookies.find(|stored| stored.cookie.name() == cookie_name)
    };
    match name {
        "get" => Ok(find().map_or(Value::Null, |stored| describe(&stored))),
        "remove" => Ok(if cookie_access::remove(&url, cookie_name) {
            json!({ "url": text, "name": cookie_name, "storeId": STORE })
        } else {
            Value::Null
        }),
        "set" => {
            let cookie = make(&details, cookie_name)?;
            let (domain, path) = (cookie.domain().map(str::to_owned), details.path.clone());
            if !cookie_access::set(&url, cookie) {
                return Err(format!(
                    "Failed to parse or set cookie named \"{cookie_name}\"."
                ));
            }
            // It need not be for the address that sets it.
            let mut found = cookie_access::cookies(|stored| {
                let cookie = &stored.cookie;
                cookie.name() == cookie_name
                    && cookie.domain() == domain.as_deref().or(url.host_str())
                    && stored.host_only == domain.is_none()
                    && path
                        .as_deref()
                        .is_none_or(|path| cookie.path() == Some(path))
            });
            Ok(match found.is_empty() {
                true => Value::Null,
                false => describe(&found.remove(0)),
            })
        }
        _ => Err(format!(
            "Sanderling does not support chrome.cookies.{name} yet."
        )),
    }
}

fn all(extension: &Extension, details: &Details) -> Result<Value, String> {
    let url = details
        .url
        .as_ref()
        .map(|url| ServoUrl::parse(url).map_err(|_| format!("Invalid url: \"{url}\".")))
        .transpose()?;
    let wanted_domain = details.domain.as_deref().map(|domain| {
        let domain = domain.trim_start_matches('.').to_ascii_lowercase();
        (format!(".{domain}"), domain)
    });
    let is_wanted = |stored: &StoredCookie| {
        let cookie = &stored.cookie;
        let is_in_domain = wanted_domain.as_ref().is_none_or(|(below, domain)| {
            cookie
                .domain()
                .is_some_and(|it| it == domain || it.ends_with(below.as_str()))
        });
        is_in_domain
            && details.name.as_deref().is_none_or(|it| it == cookie.name())
            && details
                .path
                .as_deref()
                .is_none_or(|it| Some(it) == cookie.path())
            && details
                .secure
                .is_none_or(|it| it == cookie.secure().unwrap_or(false))
            && details
                .session
                .is_none_or(|it| it == cookie.expires_datetime().is_none())
            && is_open_to(extension, stored)
    };
    let cookies = match url {
        Some(url) => {
            let mut cookies = cookie_access::cookies_for(&url);
            cookies.retain(is_wanted);
            cookies
        }
        None => cookie_access::cookies(is_wanted),
    };
    Ok(cookies.iter().map(describe).collect())
}

fn make(details: &Details, name: &str) -> Result<Cookie<'static>, String> {
    let value = details.value.clone().unwrap_or_default();
    // These would end the cookie's header early, or add other cookies to it.
    if name.contains(|c: char| c.is_control() || matches!(c, ';' | '='))
        || value.contains(|c: char| c.is_control() || c == ';')
    {
        return Err(format!("Failed to parse or set cookie named \"{name}\"."));
    }
    let mut cookie = Cookie::new(name.to_owned(), value);
    if let Some(domain) = &details.domain {
        cookie.set_domain(domain.trim_start_matches('.').to_ascii_lowercase());
    }
    if let Some(path) = &details.path {
        cookie.set_path(path.clone());
    }
    // The engine looks for these being there, not for what they say.
    if details.secure == Some(true) {
        cookie.set_secure(true);
    }
    if details.http_only == Some(true) {
        cookie.set_http_only(true);
    }
    match details.same_site.as_deref() {
        Some("no_restriction") => cookie.set_same_site(SameSite::None),
        Some("lax") => cookie.set_same_site(SameSite::Lax),
        Some("strict") => cookie.set_same_site(SameSite::Strict),
        _ => {}
    }
    if let Some(end) = details.expiration_date {
        // Extensions use dates far in the future for ones that are to stay.
        let end = end.clamp(0.0, 200_000_000_000.0) as i64;
        let end = OffsetDateTime::from_unix_timestamp(end);
        cookie.set_expires(end.map_err(|error| error.to_string())?);
    }
    Ok(cookie)
}

/// Whether the extension may use the sites that get this cookie.
pub fn is_open_to(extension: &Extension, stored: &StoredCookie) -> bool {
    let cookie = &stored.cookie;
    let scheme = match cookie.secure() {
        Some(true) => "https",
        _ => "http",
    };
    let host = cookie.domain().unwrap_or_default();
    let allows = |scheme| {
        Url::parse(&format!("{scheme}://{host}/"))
            .is_ok_and(|url| extension.has_permission("cookies") && extension.has_access_to(&url))
    };
    // Those without `Secure` go to both.
    allows(scheme) || allows("https")
}

/// As `chrome.cookies.Cookie`.
fn describe(stored: &StoredCookie) -> Value {
    let cookie = &stored.cookie;
    let host = cookie.domain().unwrap_or_default();
    let end = cookie.expires_datetime();
    let mut described = json!({
        "name": cookie.name(),
        "value": cookie.value(),
        "domain": if stored.host_only { host.to_owned() } else { format!(".{host}") },
        "hostOnly": stored.host_only,
        "path": cookie.path().unwrap_or("/"),
        "secure": cookie.secure().unwrap_or(false),
        "httpOnly": cookie.http_only().unwrap_or(false),
        "sameSite": match cookie.same_site() {
            Some(SameSite::None) => "no_restriction",
            Some(SameSite::Lax) => "lax",
            Some(SameSite::Strict) => "strict",
            None => "unspecified",
        },
        "session": end.is_none(),
        "storeId": STORE,
    });
    if let Some(end) = end {
        described["expirationDate"] = json!(end.unix_timestamp_nanos() as f64 / 1e9);
    }
    described
}

/// The arguments of `chrome.cookies.onChanged`, as JSON.
pub fn describe_change(change: &Change) -> String {
    json!([{
        "removed": change.is_removed,
        "cookie": describe(&change.cookie),
        "cause": match change.cause {
            Cause::Explicit => "explicit",
            Cause::Overwrite => "overwrite",
            Cause::ExpiredOverwrite => "expired_overwrite",
            Cause::Expired => "expired",
            Cause::Evicted => "evicted",
        },
    }])
    .to_string()
}
