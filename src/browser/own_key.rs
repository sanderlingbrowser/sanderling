//! The user's own key for a large online model: the window where it is typed, the questions before
//! something is sent for the first time, and its part of the settings.
//!
//! Everything that allows more (a key, a feature, a higher limit) is asked in the browser's own
//! windows. The page with the settings can only open those, and take things back itself.

use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};

use sanderling::large_model::Online;
use sanderling::proxy::Proxies;
use sanderling_large_model::{
    Account, Ask, DOLLAR, Draw, Event, Feature, Key, LIMITS, Model, Problem, Provider, Running, Wire,
    check_key,
};
use sanderling_policy::Use;
use serde::Deserialize;
use serde_json::{Value, json};
use servo::{EventLoopWaker, WebViewId};

use super::Browser;
use crate::overlay::Overlay;
use crate::question::{Choice, Question};
use crate::sign_in::SignIn;

/// Those that ask a large model in this version. There are none for now: everything stays on this
/// computer, and the settings say nothing about keys.
const READY: &[Feature] = &[];

/// What is kept is from platform.claude.com/docs/en/manage-claude/api-and-data-retention and
/// developers.openai.com/api/docs/guides/your-data, as of 2027-01-01.
const ABOUT_KEYS: &str = "Use a large online model with your own key\n\
    \n\
    Sanderling works without one. With your key, the features that you allow can ask a large model \
    of Anthropic or OpenAI in place of the small one on this computer. Each says what it sends \
    before the first time. Private windows never use it.\n\
    \n\
    The key is kept encrypted on this computer and goes only to the company it is from, \
    not to us. That company charges your account, and can keep what is sent for 30 days, or longer \
    if its safety checks find something.\n\
    \n\
    Make a key only for Sanderling at platform.claude.com or platform.openai.com, with a \
    limit of its own.";

/// What the page with the settings asks for.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Wish {
    Add,
    Remove(Provider),
    Model(Model),
    /// In dollars a month.
    Limit(u64),
    Feature(Feature, bool),
    #[cfg(feature = "test-updates")]
    Trial,
}

/// What the user has allowed in a window of the browser.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Grant {
    /// Only for what this provider gets.
    Feature(Feature, Provider),
    /// In dollars a month.
    Limit(u64),
    #[cfg(feature = "test-updates")]
    Trial(Model),
}

pub struct OwnKey {
    account: Arc<Account>,
    wire: Arc<dyn Wire>,
    /// What the settings say about a comparison of models.
    #[cfg(feature = "test-updates")]
    trial: Arc<std::sync::Mutex<Option<String>>>,
    #[cfg(feature = "test-updates")]
    shown_trial: std::cell::RefCell<Option<String>>,
    waker: Box<dyn EventLoopWaker>,
}

/// The key that is being checked. It belongs to its window, and dropping it ends the request.
pub struct Checking {
    key: Key,
    result: Receiver<Result<(), Problem>>,
    _connection: Box<dyn Send>,
}

#[allow(dead_code, reason = "features use the rest once one is ready")]
impl OwnKey {
    pub fn new(data: &Path, proxies: Proxies, waker: Box<dyn EventLoopWaker>) -> Self {
        let account = Account::new(data.join("large-model"), policy, month);
        Self {
            account,
            wire: wire(proxies),
            #[cfg(feature = "test-updates")]
            trial: Arc::default(),
            #[cfg(feature = "test-updates")]
            shown_trial: Default::default(),
            waker,
        }
    }

    /// What is missing before a feature can ask. Without a key, `settings_page::address("ai")` is where
    /// one can be added, and [`Browser::ask_to_allow`] asks for the rest.
    pub fn is_ready(&self, feature: Feature) -> Result<(), Problem> {
        let view = self.account.view().ok_or(Problem::NoKey)?;
        let provider = feature.provider(view.model);
        if !view.keys.iter().any(|(other, _)| *other == provider) {
            return Err(Problem::NoKey);
        }
        match ready().contains(&feature) && view.agreed.contains(&feature) {
            true => Ok(()),
            false => Err(Problem::NotAgreed),
        }
    }

    /// Who would be asked now.
    pub fn provider(&self) -> Option<Provider> {
        self.account.view().map(|view| view.model.provider())
    }

    /// Whether this version has the feature at all.
    pub fn is_offered(&self, feature: Feature) -> bool {
        ready().contains(&feature)
    }

    /// Asks the model. Only for a click or a key in one of the browser's own windows. Dropping what
    /// this returns cancels it, and `on_event` is called on another thread.
    pub fn ask(
        &self,
        ask: &Ask,
        on_event: impl FnMut(Event) + Send + 'static,
    ) -> Result<Running, Problem> {
        self.is_ready(ask.feature)?;
        self.account.ask(ask, &*self.wire, on_event)
    }

    /// The same for a picture. The browser's own process may not decode it: give the file to a page of
    /// ours that runs in a locked-in process.
    pub fn draw(
        &self,
        draw: &Draw,
        on_event: impl FnMut(Event) + Send + 'static,
    ) -> Result<Running, Problem> {
        self.is_ready(draw.feature)?;
        self.account.draw(draw, &*self.wire, on_event)
    }

    /// Null without a feature that could use a key.
    fn state(&self) -> Value {
        let ready = ready();
        if ready.is_empty() {
            return Value::Null;
        }
        let view = self.account.view();
        let has_key = |model: &Model| {
            let keys = view.iter().flat_map(|view| &view.keys);
            keys.into_iter().any(|(provider, _)| *provider == model.provider())
        };
        let models = || {
            let usable = models().iter().filter(|model| has_key(model));
            let name = |model: &Model| format!("{} ({})", model.name(), model.provider().name());
            usable.map(|model| json!({ "id": model, "name": name(model) })).collect::<Vec<_>>()
        };
        let models = models();
        let agreed = view.as_ref().map(|view| view.agreed.as_slice()).unwrap_or_default();
        let features = ready.iter().map(|feature| {
            // One that only this company can do, while there is no key of it.
            let missing = view.as_ref().map(|view| feature.provider(view.model)).filter(|provider| {
                !view.iter().flat_map(|view| &view.keys).any(|(other, _)| other == provider)
            });
            json!({
                "id": feature,
                "name": feature.name(),
                "sends": feature.sends(),
                "needs": missing.map(Provider::name),
                "is_on": agreed.contains(feature),
            })
        });
        let mut limits = LIMITS;
        limits.sort_unstable();
        #[cfg(feature = "test-updates")]
        let trial = super::own_key_trial::folder().map(|_| self.shown_trial.borrow().clone().unwrap_or_default());
        #[cfg(not(feature = "test-updates"))]
        let trial = None::<String>;
        json!({
            "trial": trial,
            "is_possible": Account::is_possible(),
            "features": features.collect::<Vec<_>>(),
            "models": models,
            "limits": limits,
            "key": view.as_ref().map(|view| json!({
                "of": view.keys.iter().map(|(provider, end)| json!({
                    "id": provider,
                    "name": provider.name(),
                    "end": end,
                })).collect::<Vec<_>>(),
                "model": view.model,
                "limit": view.limit / DOLLAR,
                "spent": view.spent as f64 / DOLLAR as f64,
            })),
        })
    }
}

/// The same rules as for the models on this computer.
fn policy(feature: Feature, words: &str) -> Result<(), String> {
    let used = match feature {
        Feature::Show3d | Feature::MapWalk => Use::Learn,
        Feature::Avatars | Feature::Scenes => Use::Avatar,
    };
    sanderling_policy::check(words, used).map_err(|no| no.say)
}

/// As both of them count months.
fn month() -> String {
    chrono::Utc::now().format("%Y-%m").to_string()
}

fn ready() -> &'static [Feature] {
    #[cfg(feature = "test-updates")]
    if super::own_key_trial::folder().is_some() {
        return &[Feature::Avatars];
    } else if is_test() {
        return &Feature::ALL;
    }
    READY
}

/// Those that the settings offer.
fn models() -> &'static [Model] {
    #[cfg(feature = "test-updates")]
    if is_test() || super::own_key_trial::folder().is_some() {
        return &Model::ALL;
    }
    &[Model::Opus, Model::Sonnet, Model::Haiku, Model::Astra, Model::Sol]
}

fn wire(proxies: Proxies) -> Arc<dyn Wire> {
    #[cfg(feature = "test-updates")]
    if is_test() {
        return Arc::new(pretend::Server);
    }
    Arc::new(Online(proxies))
}

/// Whether to ask no real server, and show the settings without a feature that is ready.
#[cfg(feature = "test-updates")]
pub fn is_test() -> bool {
    std::env::var_os("SANDERLING_TEST_LARGE_MODEL").is_some()
}

#[cfg(feature = "test-updates")]
mod pretend {
    use std::time::Duration;

    use sanderling_large_model::{Part, Request, Wire};
    use serde_json::{Value, json};

    /// Takes keys that end with "good", and gives every question to a company the same answer: a 3D
    /// model from Anthropic, and a figure from OpenAI.
    pub struct Server;

    impl Wire for Server {
        fn send(&self, request: Request, mut on_part: Box<dyn FnMut(Part) + Send>) -> Box<dyn Send> {
            std::thread::spawn(move || {
                let is_good = request.headers.iter().any(|header| header.value.ends_with("good"));
                on_part(Part::Status(if is_good { 200 } else { 401 }));
                if is_good && request.body.is_some() {
                    if request.path.ends_with("/messages") {
                        answer(&mut on_part);
                    } else {
                        for event in [
                            r#"{"type":"response.output_text.delta","delta":"ball 0 1 0 size 1 1 1"}"#,
                            r#"{"type":"response.completed","response":{"usage":{"input_tokens":1000,"output_tokens":1000}}}"#,
                        ] {
                            on_part(Part::Bytes(format!("data: {event}\n\n").into_bytes()));
                        }
                    }
                }
                on_part(Part::End(Ok(())));
            });
            Box::new(())
        }
    }

    fn answer(on_part: &mut dyn FnMut(Part)) {
        let model = sanderling_models::get("water-molecule").expect("comes with the browser");
        let mut send = |event: Value| {
            let name = event["type"].as_str().unwrap_or_default();
            on_part(Part::Bytes(format!("event: {name}\ndata: {event}\n\n").into_bytes()));
            std::thread::sleep(Duration::from_millis(100));
        };
        send(json!({"type": "message_start", "message": {"usage": {"input_tokens": 9}}}));
        send(json!({"type": "content_block_start", "index": 0,
            "content_block": {"type": "text", "text": ""}}));
        let letters: Vec<char> = model.description.chars().collect();
        for text in letters.chunks(200).map(String::from_iter) {
            send(json!({"type": "content_block_delta", "index": 0,
                "delta": {"type": "text_delta", "text": text}}));
        }
        send(json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"},
            "usage": {"output_tokens": 9}}));
        send(json!({"type": "message_stop"}));
    }
}

impl Browser {
    pub(super) fn own_key_state(&self) -> Value {
        self.shared.own_key.as_ref().map_or(Value::Null, OwnKey::state)
    }

    /// What the page with the settings asks for, in the tab with this page.
    pub(super) fn own_key_wish(&mut self, page: WebViewId, wish: Wish) -> Result<(), String> {
        let shared = self.shared.clone();
        let Some(own) = shared.own_key.as_ref().filter(|_| !ready().is_empty()) else {
            return Ok(());
        };
        let say = |problem: Problem| problem.to_string();
        match wish {
            Wish::Add => self.ask_for_key(page),
            Wish::Remove(provider) => own.account.remove(provider).map_err(say)?,
            Wish::Model(model) => own.account.set_model(model).map_err(say)?,
            Wish::Limit(limit) => {
                let now = own.account.view().ok_or(Problem::NoKey).map_err(say)?.limit;
                if !LIMITS.contains(&limit) {
                    return Ok(());
                }
                if limit * DOLLAR > now {
                    self.ask_to_allow(page, Grant::Limit(limit));
                } else {
                    own.account.lower_limit(limit * DOLLAR).map_err(say)?;
                }
            }
            Wish::Feature(feature, true) => {
                let model = own.account.view().ok_or(Problem::NoKey).map_err(say)?.model;
                self.ask_to_allow(page, Grant::Feature(feature, feature.provider(model)));
            }
            #[cfg(feature = "test-updates")]
            Wish::Trial => {
                let model = own.account.view().ok_or(Problem::NoKey).map_err(say)?.model;
                self.ask_to_allow(page, Grant::Trial(model));
            }
            Wish::Feature(feature, false) => own.account.turn_off(feature).map_err(say)?,
        }
        Ok(())
    }

    /// Opens the window for a key over a page of the browser's own.
    fn ask_for_key(&mut self, page: WebViewId) {
        let has_one = self.password_windows.iter().any(|window| window.page == page);
        if has_one || !Account::is_possible() {
            return;
        }
        let room = self.room();
        let context = self.context.clone();
        let window = SignIn::for_key(page, ABOUT_KEYS, context, &mut self.fonts, room);
        self.password_windows.push(window);
        if self.password_window().is_some() {
            self.focus_address(false);
        }
        self.window.request_redraw();
    }

    /// The user wants to add what is in this window.
    pub(super) fn check_key(&mut self, index: usize) {
        let shared = self.shared.clone();
        let Some(own) = &shared.own_key else { return };
        let window = &mut self.password_windows[index];
        // Nothing but a key may leave the computer, such as a password in the clipboard.
        let key = match Key::parse(window.key()) {
            Ok(key) => key,
            Err(mistake) => return window.tell(mistake.text(), &mut self.fonts),
        };
        window.tell(&format!("Asking {} whether the key is right…", key.provider().host()), &mut self.fonts);
        let (sender, result) = channel();
        let waker = std::sync::Mutex::new(own.waker.clone_box());
        let then = move |answer| {
            let _ = sender.send(answer);
            waker.lock().unwrap_or_else(std::sync::PoisonError::into_inner).wake();
        };
        let connection = check_key(&key, &*own.wire, then);
        if let Some(checking) = window.checking() {
            *checking = Some(Checking { key, result, _connection: connection });
        }
    }

    /// Takes the key once it was found to be right.
    pub(super) fn update_own_key(&mut self) {
        let shared = self.shared.clone();
        let Some(own) = &shared.own_key else { return };
        #[cfg(feature = "test-updates")]
        {
            let news = own.trial.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
            if *own.shown_trial.borrow() != news {
                own.shown_trial.replace(news);
                shared.are_settings_stale.set(true);
            }
        }
        let windows = &mut self.password_windows;
        let found = windows.iter_mut().enumerate().find_map(|(index, window)| {
            let checking = window.checking()?;
            let result = checking.as_ref()?.result.try_recv().ok()?;
            Some((index, checking.take()?.key, result))
        });
        let Some((index, key, result)) = found else { return };
        // A normal key may be for other models only, and is a key all the same.
        let result = match result {
            Err(Problem::Status(403 | 404)) => Ok(()),
            result => result,
        };
        match result.and_then(|()| own.account.set_key(&key)) {
            Ok(()) => {
                windows.remove(index);
                shared.are_settings_stale.set(true);
                self.update_ime();
            }
            Err(problem) => windows[index].tell(&problem.to_string(), &mut self.fonts),
        }
        self.window.request_redraw();
    }

    /// Asks before something is sent for a feature for the first time, or before more is spent.
    pub(super) fn ask_to_allow(&mut self, page: WebViewId, grant: Grant) {
        // Words that wait from before are not meant now.
        self.wanted_model = None;
        if self.overlays.iter().any(|overlay| overlay.is_question() && overlay.page == Some(page)) {
            return;
        }
        let (title, text, yes) = match grant {
            Grant::Feature(feature, provider) => (
                format!("Use your API key for \"{}\"?", feature.name()),
                format!(
                    "Each time you use it, it sends {}. This goes to {}, which charges your \
                     account and can keep it for 30 days, or longer if its safety checks find \
                     something. You can turn this off in the settings.",
                    feature.sends(),
                    provider.name()
                ),
                "Allow",
            ),
            Grant::Limit(limit) => (
                format!("Spend up to ${limit} a month?"),
                "Anthropic or OpenAI charges your account for what Sanderling asks with your key.".into(),
                "Raise the limit",
            ),
            #[cfg(feature = "test-updates")]
            Grant::Trial(model) => {
                let Some(trial) = super::own_key_trial::Trial::load() else { return };
                let own = self.shared.own_key.as_ref();
                let Some(left) = trial.left(model).filter(|left| !left.is_empty()) else { return };
                let Some(Ok(cost)) = own.map(|own| trial.highest_cost(&own.account, left)) else {
                    return;
                };
                (
                    format!("Ask {} for {} figures?", model.name(), left.len()),
                    format!(
                        "This costs ${cost:.2} at the most, and most likely less. {} charges your \
                         account. It gets {} wishes that were written for this test, and stops \
                         before it could go past your limit for the month.",
                        model.provider().name(),
                        left.len()
                    ),
                    "Start",
                )
            }
        };
        let question = Question {
            title,
            text,
            groups: Vec::new(),
            choices: vec![(yes, Choice::Grant(grant)), ("Cancel", Choice::Close)],
        };
        let (context, room) = (self.context.clone(), self.room());
        let overlay = Overlay::ask(Some(page), question, context, &mut self.fonts, room);
        self.overlays.push(overlay);
        self.window.request_redraw();
    }

    pub(super) fn grant(&mut self, grant: Grant) {
        let shared = self.shared.clone();
        let Some(own) = &shared.own_key else { return };
        let result = match grant {
            Grant::Feature(feature, provider) => own.account.agree(feature, provider),
            Grant::Limit(limit) => own.account.raise_limit(limit * DOLLAR),
            #[cfg(feature = "test-updates")]
            Grant::Trial(model) => {
                let waker = own.waker.clone_box();
                let waker = std::sync::Mutex::new(waker);
                let wake = move || {
                    waker.lock().unwrap_or_else(std::sync::PoisonError::into_inner).wake();
                };
                if let Some(trial) = super::own_key_trial::Trial::load() {
                    // The question has said what is sent, and to whom.
                    if let Err(problem) = own.account.agree(Feature::Avatars, model.provider()) {
                        eprintln!("sanderling: {problem}");
                    }
                    trial.run(own.account.clone(), own.wire.clone(), model, own.trial.clone(), wake);
                }
                Ok(())
            }
        };
        if let Err(problem) = &result {
            eprintln!("sanderling: {problem}");
        }
        shared.are_settings_stale.set(true);
        if matches!(grant, Grant::Feature(Feature::Show3d, _)) {
            self.allowed_model(result.is_ok());
        }
    }
}
