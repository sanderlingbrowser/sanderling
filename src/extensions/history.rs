//! `chrome.history`: what extensions may know and change about where the user has been.

use std::sync::mpsc::{Receiver, TryRecvError, channel};

use serde_json::{Value, json};
use servo::StringRequest;
use url::Url;

use super::calls::Answer;
use super::session::milliseconds;
use super::{Extensions, PastQuery, Visited};

/// The same as in Chrome.
const MOST: usize = 100;
const DAY: f64 = 24.0 * 60.0 * 60.0 * 1000.0;
const NOTHING: &str = r#"{"value":[]}"#;

/// A script that waits for something that the thread of the history looks up.
pub(super) enum Wait {
    Pages(Receiver<Vec<Visited>>, StringRequest),
    Visits(Receiver<Vec<i64>>, StringRequest),
}

impl Extensions {
    /// `chrome.history.search` and `chrome.history.getVisits`.
    pub(super) fn look_back(&self, api: &str, details: &Value, request: StringRequest) {
        let Some(past) = self.history.borrow().clone() else {
            return request.success(NOTHING.into());
        };
        let wait = if api == "history.search" {
            let (answer, result) = channel();
            let number = |name: &str| details[name].as_f64();
            let most = details["maxResults"].as_u64().map_or(MOST, |most| most as usize);
            let query = PastQuery {
                text: details["text"].as_str().unwrap_or_default().to_owned(),
                from: number("startTime").unwrap_or_else(|| milliseconds() - DAY) as i64,
                to: number("endTime").map_or(i64::MAX, |to| to as i64),
                // None at all means all of them.
                most: if most == 0 { usize::MAX } else { most },
            };
            past.find(query, answer);
            Wait::Pages(result, request)
        } else {
            let Some(url) = details["url"].as_str() else {
                return request.failure("Url is invalid.".into());
            };
            let (answer, result) = channel();
            past.visits(url, answer);
            Wait::Visits(result, request)
        };
        self.history_waits.borrow_mut().push(wait);
    }

    /// Hands out what has been found.
    pub(super) fn pass_on_history(&self) {
        if self.history_waits.borrow().is_empty() {
            return;
        }
        let waits = self.history_waits.take();
        let left = waits.into_iter().filter_map(|wait| match wait {
            Wait::Pages(result, request) => match result.try_recv() {
                Err(TryRecvError::Empty) => Some(Wait::Pages(result, request)),
                found => {
                    let pages = found.unwrap_or_default();
                    answer(request, pages.iter().map(describe).collect());
                    None
                }
            },
            Wait::Visits(result, request) => match result.try_recv() {
                Err(TryRecvError::Empty) => Some(Wait::Visits(result, request)),
                found => {
                    let visits = found.unwrap_or_default();
                    let visits = visits.iter().map(|time| {
                        json!({
                            "id": "0", "visitId": time.to_string(), "visitTime": time,
                            "referringVisitId": "0", "transition": "link", "isLocal": true,
                        })
                    });
                    answer(request, visits.collect());
                    None
                }
            },
        });
        let left: Vec<_> = left.collect();
        self.history_waits.borrow_mut().extend(left);
    }

    /// The other functions, which only change something.
    pub(super) fn change_history(&self, name: &str, details: &Value) -> Answer {
        let Some(past) = self.history.borrow().clone() else {
            return Ok(None);
        };
        match name {
            "addUrl" | "deleteUrl" => {
                let url = details["url"].as_str().and_then(|url| Url::parse(url).ok());
                let url = url.ok_or("Url is invalid.")?;
                if name == "addUrl" {
                    past.add(&url);
                } else {
                    past.forget(url.as_str());
                }
            }
            "deleteRange" => {
                let number = |name: &str| details[name].as_f64().ok_or("A time is missing.");
                past.forget_between(number("startTime")? as i64, number("endTime")? as i64);
            }
            "deleteAll" => past.clear(None),
            _ => return Err(format!("Sanderling does not support chrome.history.{name} yet.")),
        }
        Ok(None)
    }

    /// Tells extensions where the user has come to.
    pub fn visited(&self, url: &Url, title: &str) {
        let now = milliseconds() as i64;
        let page = Visited {
            url: url.to_string(),
            title: title.to_owned(),
            last: now,
            visits: 1,
            typed: 0,
        };
        self.fire("history.onVisited", &json!([describe(&page)]).to_string());
    }
}

fn answer(request: StringRequest, found: Vec<Value>) {
    request.success(json!({ "value": found }).to_string());
}

/// A `HistoryItem`. The address is good enough as its id.
fn describe(page: &Visited) -> Value {
    json!({
        "id": page.url,
        "url": page.url,
        "title": page.title,
        "lastVisitTime": page.last,
        "visitCount": page.visits,
        "typedCount": page.typed,
    })
}
