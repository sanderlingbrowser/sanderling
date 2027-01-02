//! A 3D model of any words that the user has selected on a page. A large online model writes it, with
//! the user's own key, and only after a click in the menu. It gets the words alone.

use sanderling_large_model::{Ask, Asker, Event, Feature, Problem};
use sanderling_models::asking;
use servo::WebViewId;

use super::Browser;
use super::own_key::Grant;
use crate::model_page::making::{self, Made, Maker};

/// Most descriptions are about this long, in characters.
const USUAL: f32 = 11_000.;

impl Browser {
    /// Whether there is a key, and so somebody to ask.
    pub(super) fn can_make_models(&self) -> bool {
        let own = self.shared.own_key.as_ref();
        own.is_some_and(|own| match own.is_ready(Feature::Show3d) {
            Ok(()) => true,
            Err(problem) => problem == Problem::NotAgreed && own.is_offered(Feature::Show3d),
        })
    }

    /// The user wants a model of these words from this page.
    pub(super) fn make_model(&mut self, page: WebViewId, words: String) {
        let shared = self.shared.clone();
        let Some(own) = &shared.own_key else { return };
        if own.is_ready(Feature::Show3d) == Err(Problem::NotAgreed) {
            let Some(provider) = own.provider() else { return };
            self.ask_to_allow(page, Grant::Feature(Feature::Show3d, provider));
            self.wanted_model = Some((page, words));
            return;
        }
        let schema = asking::schema();
        let url = making::begin(words.clone(), Maker::Large, |report| {
            let ask = Ask {
                feature: Feature::Show3d,
                by: Asker::Person,
                is_private: crate::private::is_private(),
                instructions: asking::INSTRUCTIONS,
                words: "Make a 3D model of what the selected words name.",
                // Whoever wrote the page chose them, so they are nothing that the user says.
                page_text: Some(&words),
                schema: Some(&schema),
                longest_answer: asking::LONGEST_ANSWER,
            };
            let mut report = Some(report);
            let on_event = move |event| match event {
                Event::Progress(0) => {}
                Event::Progress(count) => {
                    if let Some(report) = &report {
                        // Nobody knows how long it gets, so the last part takes what it takes.
                        report.progress((count as f32 / USUAL).min(0.95));
                    }
                }
                Event::Done(text) => {
                    if let Some(report) = report.take() {
                        report.done(Made::Description(text));
                    }
                }
                // Only asked for with pictures, so this has no use for one.
                Event::Drawn(_) => {
                    if let Some(report) = report.take() {
                        report.failed(Problem::Unusable.to_string());
                    }
                }
                Event::Failed(problem) => {
                    if let Some(report) = report.take() {
                        report.failed(problem.to_string());
                    }
                }
            };
            let running = own.ask(&ask, on_event).map_err(|problem| problem.to_string())?;
            Ok(Box::new(running))
        });
        let Some(url) = url else { return };
        match self.tabs.open_new(Some(url.clone()), true) {
            Some(webview) => making::belongs(&url, webview.id()),
            None => making::cancel(&url),
        }
    }

    /// Goes on once the user has allowed it, and forgets it if not.
    pub(super) fn allowed_model(&mut self, is_allowed: bool) {
        if let Some((page, words)) = self.wanted_model.take().filter(|_| is_allowed) {
            self.make_model(page, words);
        }
    }
}
