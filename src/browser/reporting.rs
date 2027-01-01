//! Opens the page for telling us about a problem, and answers it. See `crate::report_page` for what
//! a report says. Nothing is sent before the user presses a button on that page.

use std::path::Path;
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use sanderling::{crashes, other_apps};
use serde::Deserialize;
use serde_json::{Value, json};

use super::Browser;
use crate::notice::Notice;
use crate::report_page::{
    Kind, MAIL, Problem, Report, address, address_to_report, collector, latest_errors,
};
use crate::settings_page::Question;
use crate::system_name;
use crate::updates::name_of_this_version;

const CRASHED_BUTTONS: [&str; 2] = ["Reload", "Report it…"];
/// Nobody has more of these pages open.
const MOST_PROBLEMS: usize = 20;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Wish {
    /// What there is to report. The number is that of the address, or nothing that is known.
    Get(Option<u64>),
    Send(Report),
    Mail(Report),
}

impl Browser {
    /// Opens the page for a problem with what the active tab shows.
    pub(super) fn report_problem(&mut self, kind: Kind) {
        let url = self.tabs.url();
        let page = url.as_ref().and_then(address_to_report);
        let ad_blocking = (url.as_ref()).filter(|_| page.is_some()).map(|url| {
            self.ad_blocker.is_on() && !self.ad_blocker.is_allowed_by_user(url)
        });
        self.open_report(Problem { kind, page, ad_blocking });
    }

    /// The whole browser has crashed. What is open now has nothing to do with that.
    pub(super) fn report_browser_crash(&mut self) {
        self.open_report(Problem { kind: Kind::Crash, ..Problem::default() });
    }

    fn open_report(&mut self, problem: Problem) {
        // Nobody can guess it, and after a restart no old page finds another problem under it.
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let number = now.map_or(0, |now| now.as_millis() as u64);
        let mut problems = self.shared.problems.borrow_mut();
        if problems.len() == MOST_PROBLEMS {
            problems.remove(0);
        }
        problems.push((number, problem));
        drop(problems);
        // A private window opens it in a normal one, which knows nothing of the private page.
        self.go(address(number), true, true);
    }

    pub(super) fn answer_report(&self, question: Question) {
        let wish = match Wish::deserialize(&question.content) {
            Ok(wish) => wish,
            Err(error) => return question.answer(json!({ "error": error.to_string() })),
        };
        match wish {
            Wish::Get(number) => question.answer(self.problem(number)),
            Wish::Send(report) | Wish::Mail(report) if !report.is_right() => {
                question.answer(json!({ "error": "This is too long." }));
            }
            Wish::Mail(report) => {
                let Some(mail) = report.mail() else {
                    return question.answer(json!({ "error": "This is too long for an email." }));
                };
                // Starting another program can take a while.
                thread::spawn(move || match other_apps::open(&mail) {
                    true => question.answer(json!({})),
                    false => question.answer(json!({ "error": "No email program could be opened." })),
                });
            }
            Wish::Send(report) => {
                let text = serde_json::to_string(&report).ok();
                let (Some(address), Some(text)) = (collector(), text) else {
                    return question.answer(json!({ "error": "This cannot be sent." }));
                };
                let downloader = self.servo.network_manager().downloader();
                thread::spawn(move || match downloader.send(address, text) {
                    true => question.answer(json!({})),
                    false => question.answer(json!({
                        "error": "It did not arrive. Check your connection, and try again."
                    })),
                });
            }
        }
    }

    fn problem(&self, number: Option<u64>) -> Value {
        let problems = self.shared.problems.borrow();
        let problem = (problems.iter().find(|(known, _)| Some(*known) == number))
            .map(|(_, problem)| problem.clone())
            .unwrap_or_default();
        let read = |data: &Path| std::fs::read_to_string(data.join(crashes::FILE)).ok();
        let crashes = self.data.as_deref().and_then(read).unwrap_or_default();
        json!({
            "problem": problem,
            "version": name_of_this_version(),
            "system": system_name::get(),
            "errors": latest_errors(&crashes),
            "mail": MAIL,
            "can_send": collector().is_some(),
        })
    }

    /// Offers to reload a page that has crashed, and to report that. Goes with the tab.
    pub(super) fn update_crash_notice(&mut self) {
        let crash = self.tabs.crash();
        if self.notice.is_none() {
            self.crash_notice = None;
        }
        if self.crash_notice.is_some() && self.crash_notice != crash {
            self.close_crash_notice();
        }
        // Other notices first. Their turn ends with an answer or after a while.
        if crash.is_none() || crash == self.closed_crash_notice || self.notice.is_some() {
            return;
        }
        let room = self.room();
        let (context, fonts) = (self.context.clone(), &mut self.fonts);
        let text = "This page crashed.";
        self.notice = Some(Notice::new(context, text, &CRASHED_BUTTONS, fonts, room));
        self.crash_notice = crash;
        self.window.request_redraw();
    }

    fn close_crash_notice(&mut self) {
        self.crash_notice = None;
        self.notice = None;
        self.window.request_redraw();
    }

    /// None if the notice was closed without a choice.
    pub(super) fn answer_crash_notice(&mut self, crash: u64, button: Option<usize>) {
        self.close_crash_notice();
        match button.map(|button| CRASHED_BUTTONS[button]) {
            Some("Reload") => self.tabs.reload(),
            // It comes again with the tab, for reloading.
            Some(_) => self.report_problem(Kind::Crash),
            None => self.closed_crash_notice = Some(crash),
        }
    }
}
