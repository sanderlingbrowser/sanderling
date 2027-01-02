//! Links for other apps on the computer, such as `mailto:` or `zoommtg:`. The user is asked before
//! one opens, because any page can lead to them at any time.

use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;

use sanderling::extensions::SCHEME;
use sanderling::other_apps::{self, App};
use servo::{EventLoopWaker, WebViewId};
use url::Url;

use super::Browser;
use crate::overlay::Overlay;
use crate::question::{Choice, Question};
use crate::tabs::{AppLink, is_of_same_site};

/// What another thread has found out, as the system can take its time.
enum News {
    Found(AppLink, Option<App>),
    /// The app did not open.
    Failed(Option<WebViewId>),
}

pub(super) struct AppLinks {
    sender: Sender<News>,
    news: Receiver<News>,
    /// Whether the system is looking for an app.
    is_looking: bool,
    /// The pages with a question, and where they were when it came.
    asked_on: Vec<(Option<WebViewId>, Option<Url>)>,
}

impl Default for AppLinks {
    fn default() -> Self {
        let (sender, news) = channel();
        Self {
            sender,
            news,
            is_looking: false,
            asked_on: Vec::new(),
        }
    }
}

impl Browser {
    pub(super) fn update_app_links(&mut self) {
        self.drop_old_app_questions();
        while let Ok(news) = self.app_links.news.try_recv() {
            match news {
                News::Found(link, app) => {
                    self.app_links.is_looking = false;
                    let page = link.page;
                    let question = self.app_question(link, app);
                    self.show_app_question(page, question);
                }
                News::Failed(page) => {
                    let question = Question {
                        title: "The app did not open".into(),
                        text:
                            "The system could not hand the link to it. The link may be too long, \
                               or the app may have to be installed again."
                                .into(),
                        groups: Vec::new(),
                        choices: vec![("OK", Choice::KeepHere)],
                    };
                    self.show_app_question(page, question);
                }
            }
        }
        // One at a time for each page, and the others are gone.
        let mut links = self.tabs.app_links.take();
        links.retain(|link| !self.has_app_question(link.page));
        if !self.app_links.is_looking && !links.is_empty() {
            let link = links.remove(0);
            self.app_links.is_looking = true;
            self.for_app_links(move || {
                let app = other_apps::app_for(&link.url);
                Some(News::Found(link, app))
            });
        }
        *self.tabs.app_links.borrow_mut() = links;
    }

    /// Does something on another thread, and brings what comes of it here.
    fn for_app_links(&self, work: impl FnOnce() -> Option<News> + Send + 'static) {
        let sender = self.app_links.sender.clone();
        let waker = self.waker.clone_box();
        thread::spawn(move || {
            if let Some(news) = work() {
                let _ = sender.send(news);
                waker.wake();
            }
        });
    }

    fn has_app_question(&self, page: Option<WebViewId>) -> bool {
        self.overlays
            .iter()
            .any(|overlay| overlay.is_app_question() && overlay.page == page)
    }

    /// A question goes when its page has gone to another site, as in Chrome. Many pages go on to
    /// one that says "You can close this tab now".
    fn drop_old_app_questions(&mut self) {
        let mut asked_on = std::mem::take(&mut self.app_links.asked_on);
        asked_on.retain(|(page, url)| {
            let now = page.and_then(|page| self.tabs.url_of(page));
            let is_there = match (url, &now) {
                (Some(before), Some(now)) => is_of_same_site(before, now),
                (before, now) => before.is_none() && now.is_none(),
            };
            is_there && self.has_app_question(*page)
        });
        let count = self.overlays.len();
        self.overlays.retain(|overlay| {
            !overlay.is_app_question() || asked_on.iter().any(|(page, _)| *page == overlay.page)
        });
        if self.overlays.len() < count {
            self.window.request_redraw();
        }
        self.app_links.asked_on = asked_on;
    }

    fn show_app_question(&mut self, page: Option<WebViewId>, question: Question) {
        let is_gone = page.is_some_and(|page| !self.tabs.has(page));
        if is_gone || self.has_app_question(page) {
            return;
        }
        // The user has to see what the question is about.
        if let Some(page) = self.tabs.page().filter(|it| Some(it.id()) == page)
            && self.tabs.is_fullscreen.get()
        {
            page.exit_fullscreen();
        }
        let room = self.room();
        let url = page.and_then(|page| self.tabs.url_of(page));
        self.app_links.asked_on.push((page, url));
        let context = self.context.clone();
        let overlay = Overlay::ask(page, question, context, &mut self.fonts, room);
        self.overlays.push(overlay);
        self.window.request_redraw();
    }

    fn app_question(&self, link: AppLink, app: Option<App>) -> Question {
        let from = link.from.as_ref().and_then(|from| match from.scheme() {
            SCHEME => Some(self.extensions.name_and_icon(from.host_str()?)?.0),
            _ => from.host_str().map(str::to_owned),
        });
        let from = from.unwrap_or_else(|| match link.is_from_user {
            true => "This".into(),
            false => "A page that does not say where it is from".into(),
        });
        question(&from, link.is_from_user, link.url, app)
    }

    /// The user wants that.
    pub(super) fn open_app(&mut self, url: Url) {
        let page = self.tabs.page().map(|page| page.id());
        self.for_app_links(move || (!other_apps::open(&url)).then_some(News::Failed(page)));
    }
}

/// `from` is the site, or what stands for it.
fn question(from: &str, is_from_user: bool, url: Url, app: Option<App>) -> Question {
    let scheme: String = url.scheme().chars().take(40).collect();
    let Some(app) = app else {
        let text = match is_from_user {
            true => format!("No app on this computer opens links that start with \"{scheme}:\"."),
            false => format!(
                "{from} wants to open a link that starts with \"{scheme}:\", but no app on this \
                 computer opens those."
            ),
        };
        return Question {
            title: "No app for this link".into(),
            text: format!("{text}\nIf you have the app, open it once or install it again."),
            groups: Vec::new(),
            choices: vec![("OK", Choice::KeepHere)],
        };
    };
    let (title, app) = match app.name {
        Some(name) => (format!("Open {name}?"), name),
        None => (
            "Open another app?".into(),
            format!("the app for links that start with \"{scheme}:\""),
        ),
    };
    let text = match is_from_user {
        true => format!("This link is for {app}."),
        false => format!("{from} wants to open a link in {app}."),
    };
    Question {
        title,
        text,
        groups: Vec::new(),
        choices: vec![("Open", Choice::OpenApp(url)), ("Cancel", Choice::KeepHere)],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn questions_name_the_site_and_the_app() {
        let ask = |name: Option<&str>| {
            let url = Url::parse("some-app://sign-in?code=secret").unwrap();
            let name = name.map(str::to_owned);
            question("example.com", false, url, Some(App { name }))
        };
        let named = ask(Some("Some App"));
        assert_eq!(named.title, "Open Some App?");
        assert_eq!(named.text, "example.com wants to open a link in Some App.");
        assert!(ask(None).text.contains("\"some-app:\""));
        let url = Url::parse("some-app://sign-in?code=secret").unwrap();
        let none = question("example.com", false, url, None);
        assert!(matches!(none.choices[..], [("OK", Choice::KeepHere)]));
        assert!(none.text.contains("example.com") && !none.text.contains("secret"));
    }
}
