//! Counts how many people use the browser, without knowing who they are.
//!
//! Once on each day that somebody uses it, the browser sends one small report to
//! metrics.sanderlingbrowser.com, which adds it to the sums of that day. This computer remembers
//! whether it has been counted, so the report needs no number that would tell one user from
//! another. metrics/README.md has all that is sent, and what happens to it.
//!
//! Nothing is sent before a note in the window has told the user about it. Only the versions that
//! people download count, and only when somebody presses a key or a button in a normal window. What
//! nobody uses by hand does not: agents, measurements, tests and private windows.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use chrono::{Datelike, Days, NaiveDate, Utc};
use sanderling::whole_file;
use serde::{Deserialize, Serialize};
use servo::Downloader;
use url::Url;

use crate::updates;

const ADDRESS: &str = "https://metrics.sanderlingbrowser.com/v1/report";
/// Set to 0 where the browser is tested.
const SWITCH: &str = "SANDERLING_USAGE";
const FILE: &str = "usage.json";

/// How long to wait after a failure, and how often to look for a new day.
const RETRY_AFTER: Duration = Duration::from_secs(30 * 60);
const LOOK_EVERY: Duration = Duration::from_secs(60);

/// What this computer remembers.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
struct Record {
    /// Whether the user has been told.
    is_told: bool,
    /// Whether the browser is new here and nobody has counted that yet.
    is_new: bool,
    /// When it was counted for the first time, such as "2026-12-28". None if it was in use before
    /// there were reports.
    first_day: Option<String>,
    /// When it was counted last.
    last_day: Option<String>,
    /// Whether the user does not want it, in whatever profile that was said.
    is_off: bool,
}

/// All that is ever sent.
#[derive(Clone, Debug, PartialEq, Serialize)]
struct Report {
    /// The first one of the day, as every report is.
    daily: bool,
    /// The first one of the month.
    monthly: bool,
    /// The first one ever.
    new: bool,
    /// Whether the first one was exactly 7 or 30 days ago.
    day7: bool,
    day30: bool,
    platform: &'static str,
    version: String,
}

impl Record {
    fn read(path: &Path) -> Option<Self> {
        serde_json::from_slice(&std::fs::read(path).ok()?).ok()
    }

    /// The report for this day. None if it has been counted.
    fn report(&self, today: NaiveDate, version: &str) -> Option<Report> {
        let last = self.last_day.as_deref().and_then(day);
        if last == Some(today) {
            return None;
        }
        let first = self.first_day.as_deref().and_then(day);
        let is_after = |days| first.and_then(|first| first.checked_add_days(Days::new(days))) == Some(today);
        let month = |day: NaiveDate| (day.year(), day.month());
        Some(Report {
            daily: true,
            monthly: last.map(month) != Some(month(today)),
            new: self.is_new,
            day7: is_after(7),
            day30: is_after(30),
            platform: std::env::consts::OS,
            version: version.to_owned(),
        })
    }

    fn was_counted(&mut self, today: NaiveDate) {
        let today = today.to_string();
        if std::mem::take(&mut self.is_new) {
            self.first_day = Some(today.clone());
        }
        self.last_day = Some(today);
    }

    fn save(&self, path: &Path) {
        let text = serde_json::to_vec_pretty(self).map_err(std::io::Error::other);
        if let Err(error) = text.and_then(|text| whole_file::write(path, &text)) {
            eprintln!("sanderling: could not save {}: {error}", path.display());
        }
    }
}

fn day(text: &str) -> Option<NaiveDate> {
    text.parse().ok()
}

pub struct Usage {
    address: Url,
    version: String,
    downloader: Downloader,
    path: PathBuf,
    record: Arc<Mutex<Record>>,
    is_on: Arc<AtomicBool>,
    is_sending: Arc<AtomicBool>,
    /// When to look again whether there is something to send.
    next: Mutex<Option<Instant>>,
}

impl Usage {
    /// `data` is the browser's folder, and `is_new` says whether it has just been made. Returns
    /// None if this copy does not count.
    pub fn start(is_on: bool, is_new: bool, data: &Path, downloader: Downloader) -> Option<Self> {
        let is_test = std::env::var(SWITCH).is_ok_and(|value| value == "0")
            // As GitHub and others say that nobody is there.
            || std::env::var_os("CI").is_some();
        let version = version().filter(|_| !is_test)?;
        let path = data.join(FILE);
        let record = Record::read(&path).unwrap_or_else(|| {
            let record = Record {
                is_new,
                ..Record::default()
            };
            // At the next start, the folder is no longer new.
            record.save(&path);
            record
        });
        Some(Self {
            address: address(),
            version,
            downloader,
            path,
            is_on: Arc::new(AtomicBool::new(is_on && !record.is_off)),
            record: Arc::new(Mutex::new(record)),
            is_sending: Arc::default(),
            next: Mutex::default(),
        })
    }

    /// Whether the user has to be told first.
    pub fn is_unknown(&self) -> bool {
        self.is_on() && !lock(&self.record).is_told
    }

    /// The user has seen the note.
    pub fn told(&self) {
        let mut record = self.newest();
        record.is_told = true;
        record.save(&self.path);
        drop(record);
        *lock(&self.next) = None;
    }

    /// What another profile, which is a process of its own, may have written since.
    fn newest(&self) -> MutexGuard<'_, Record> {
        let mut record = lock(&self.record);
        if let Some(newest) = Record::read(&self.path) {
            *record = newest;
        }
        record
    }

    pub fn is_on(&self) -> bool {
        self.is_on.load(Ordering::Relaxed)
    }

    pub fn turn(&self, is_on: bool) {
        self.is_on.store(is_on, Ordering::Relaxed);
        let mut record = self.newest();
        record.is_off = !is_on;
        record.save(&self.path);
        drop(record);
        *lock(&self.next) = None;
    }

    /// Somebody has pressed something. Sends the report if there is none yet for this day.
    pub fn used(&self) {
        let now = Instant::now();
        let mut next = lock(&self.next);
        if next.is_some_and(|next| now < next) {
            return;
        }
        *next = Some(now + LOOK_EVERY);
        if !self.is_on() || self.is_unknown() || self.is_sending.load(Ordering::Relaxed) {
            return;
        }
        let today = Utc::now().date_naive();
        let record = self.newest();
        if record.is_off {
            return self.is_on.store(false, Ordering::Relaxed);
        }
        let report = record.report(today, &self.version);
        drop(record);
        let Some(report) = report else {
            return;
        };
        let Ok(text) = serde_json::to_string(&report) else {
            return;
        };
        *next = Some(now + RETRY_AFTER);
        let (address, downloader) = (self.address.clone(), self.downloader.clone());
        let (path, record) = (self.path.clone(), self.record.clone());
        let is_sending = self.is_sending.clone();
        is_sending.store(true, Ordering::Relaxed);
        let sending = thread::Builder::new()
            .name("Usage report".into())
            .spawn(move || {
                if downloader.send(address, text) {
                    let mut record = lock(&record);
                    record.was_counted(today);
                    record.save(&path);
                }
                is_sending.store(false, Ordering::Relaxed);
            });
        if sending.is_err() {
            self.is_sending.store(false, Ordering::Relaxed);
        }
    }
}

/// Only the versions that people download count.
fn version() -> Option<String> {
    #[cfg(feature = "test-updates")]
    if let Ok(version) = std::env::var("SANDERLING_TEST_RELEASE") {
        return Some(version);
    }
    updates::release().map(str::to_owned)
}

fn address() -> Url {
    #[cfg(feature = "test-updates")]
    if let Ok(address) = std::env::var("SANDERLING_TEST_METRICS") {
        return Url::parse(&address).expect("SANDERLING_TEST_METRICS is not an address");
    }
    Url::parse(ADDRESS).expect("the address is right")
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on(record: &mut Record, today: &str) -> Option<Report> {
        let today = day(today).unwrap();
        let report = record.report(today, "0.1.0");
        if report.is_some() {
            record.was_counted(today);
        }
        report
    }

    #[test]
    fn counts_each_day_and_month_once() {
        let mut record = Record {
            is_new: true,
            ..Record::default()
        };
        let first = on(&mut record, "2026-12-28").unwrap();
        assert!(first.daily && first.monthly && first.new && !first.day7 && !first.day30);
        assert_eq!(on(&mut record, "2026-12-28"), None);
        let second = on(&mut record, "2026-12-29").unwrap();
        assert!(!second.monthly && !second.new);
        let week = on(&mut record, "2027-01-04").unwrap();
        assert!(week.monthly && week.day7 && !week.day30);
        assert!(!on(&mut record, "2027-01-05").unwrap().day7);
        let month = on(&mut record, "2027-01-27").unwrap();
        assert!(!month.monthly && !month.day7 && month.day30);
        // The same month of another year.
        assert!(on(&mut record, "2028-01-27").unwrap().monthly);
        // A clock that was wrong does not end the counting.
        assert!(on(&mut record, "2027-01-28").is_some());
    }

    #[test]
    fn does_not_take_old_users_for_new_ones() {
        let mut record = Record::default();
        assert!(!on(&mut record, "2026-12-28").unwrap().new);
        assert!(!on(&mut record, "2027-01-04").unwrap().day7);
    }

    #[test]
    fn says_nothing_else() {
        let record = Record::default();
        let report = record.report(day("2026-12-28").unwrap(), "0.1.0-preview.10").unwrap();
        let platform = std::env::consts::OS;
        assert_eq!(
            serde_json::to_string(&report).unwrap(),
            format!(
                r#"{{"daily":true,"monthly":true,"new":false,"day7":false,"day30":false,"platform":"{platform}","version":"0.1.0-preview.10"}}"#
            )
        );
    }
}
