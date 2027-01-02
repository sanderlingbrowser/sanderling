//! Compares large models: asks for the same figures with the user's own key, and keeps the answers
//! with their time and cost. Only in builds for tests, and only with a folder in
//! `SANDERLING_TEST_WISHES` that has `wishes.json` and `instructions.txt`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sanderling_large_model::{Account, Ask, Asker, DOLLAR, Event, Feature, Model, Problem, Wire};
use serde_json::{Value, json};

/// With what the model thinks before it. The figures have about 2,000.
const LONGEST_ANSWER: u32 = 10_000;
/// An account may ask 6 times a minute.
const PAUSE: Duration = Duration::from_secs(10);
/// As long as the browser waits for one answer.
const LONGEST_WAIT: Duration = Duration::from_secs(300);

pub fn folder() -> Option<PathBuf> {
    std::env::var_os("SANDERLING_TEST_WISHES").map(PathBuf::from)
}

pub struct Trial {
    folder: PathBuf,
    wishes: Vec<String>,
    instructions: String,
}

impl Trial {
    pub fn load() -> Option<Self> {
        let folder = folder()?;
        let wishes = std::fs::read(folder.join("wishes.json")).ok()?;
        let instructions = std::fs::read_to_string(folder.join("instructions.txt")).ok()?;
        Some(Self { wishes: serde_json::from_slice(&wishes).ok()?, instructions, folder })
    }

    /// What the model was asked already, also before a restart. Nothing is asked twice, so that all
    /// starts together cannot cost more than the sum that the question says.
    fn results(&self, model: Model) -> Option<Vec<Value>> {
        match std::fs::read(self.folder_of(model).join("results.json")) {
            Ok(all) => serde_json::from_slice(&all).ok(),
            Err(error) => (error.kind() == std::io::ErrorKind::NotFound).then(Vec::new),
        }
    }

    fn folder_of(&self, model: Model) -> PathBuf {
        let name = serde_json::to_value(model).unwrap_or_default();
        self.folder.join(name.as_str().unwrap_or_default().replace(' ', "-"))
    }

    /// The wishes that are left. None if nobody can say.
    pub fn left(&self, model: Model) -> Option<&[String]> {
        Some(self.wishes.get(self.results(model)?.len()..).unwrap_or_default())
    }

    fn ask<'a>(&'a self, wish: &'a str) -> Ask<'a> {
        Ask {
            feature: Feature::Avatars,
            by: Asker::Person,
            is_private: false,
            instructions: &self.instructions,
            words: wish,
            page_text: None,
            schema: None,
            longest_answer: LONGEST_ANSWER,
        }
    }

    /// In dollars, for these wishes.
    pub fn highest_cost(&self, account: &Account, left: &[String]) -> Result<f64, Problem> {
        let costs = left.iter().map(|wish| account.highest_cost(&self.ask(wish)));
        Ok(costs.sum::<Result<u64, _>>()? as f64 / DOLLAR as f64)
    }

    /// Asks one after the other, on a thread of its own. `news` is what the settings say about it.
    pub fn run(
        self,
        account: Arc<Account>,
        wire: Arc<dyn Wire>,
        model: Model,
        news: Arc<Mutex<Option<String>>>,
        wake: impl Fn() + Send + 'static,
    ) {
        static IS_RUNNING: AtomicBool = AtomicBool::new(false);
        if IS_RUNNING.swap(true, Ordering::Relaxed) {
            return;
        }
        let work = move || {
            let say = |text: String| {
                *news.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(text);
                wake();
            };
            let folder = self.folder_of(model);
            let Some(mut results) = self.results(model) else {
                return say(format!("Stopped: results.json in {} cannot be read", folder.display()));
            };
            let keep = |results: &[Value]| {
                let all = serde_json::to_vec_pretty(results).unwrap_or_default();
                let is_kept = std::fs::create_dir_all(&folder).is_ok()
                    && std::fs::write(folder.join("results.json"), all).is_ok();
                is_kept.then_some(()).ok_or_else(|| format!("Stopped: {} cannot be written", folder.display()))
            };
            let mut sum = 0.0;
            let count = self.wishes.len();
            for (index, wish) in self.wishes.iter().enumerate().skip(results.len()) {
                say(format!("Asking {}: {} of {count}, ${sum:.2} so far", model.name(), index + 1));
                // The model is changed in the settings: what was agreed to was this one.
                if account.view().is_none_or(|view| view.model != model) {
                    return say("Stopped, as the model or the key was changed".into());
                }
                let started = Instant::now();
                // Before asking, as the program could end before there is an answer.
                results.push(json!({ "wish": wish, "problem": "The browser was closed" }));
                if let Err(problem) = keep(&results) {
                    return say(problem);
                }
                let before = spent(&account);
                let result = self.one(&account, &*wire, wish, &folder, index);
                let cost = spent(&account).saturating_sub(before);
                let (result, problem) = match result {
                    Ok(result) => (Some(result), None),
                    Err(problem) if cost > 0 => {
                        (Some(json!({ "wish": wish, "problem": problem.to_string() })), Some(problem))
                    }
                    // It was free, so it can be asked again.
                    Err(problem) => (None, Some(problem)),
                };
                results.pop();
                if let Some(mut result) = result {
                    let dollars = cost as f64 / DOLLAR as f64;
                    result["dollars"] = dollars.into();
                    sum += dollars;
                    results.push(result);
                }
                if let Err(problem) = keep(&results) {
                    return say(problem);
                }
                if let Some(problem) = problem {
                    return say(format!("Stopped after {} of {count}. {problem}", results.len()));
                }
                if index + 1 < count {
                    std::thread::sleep(PAUSE.saturating_sub(started.elapsed()) + PAUSE / 20);
                }
            }
            say(format!("Done with {}: ${sum:.2}", model.name()));
        };
        std::thread::spawn(move || {
            work();
            IS_RUNNING.store(false, Ordering::Relaxed);
        });
    }

    /// An error is one that the next wish would have too.
    fn one(
        &self,
        account: &Arc<Account>,
        wire: &dyn Wire,
        wish: &str,
        folder: &Path,
        index: usize,
    ) -> Result<Value, Problem> {
        let started = Instant::now();
        let (sender, events) = channel();
        let running = account.ask(&self.ask(wish), wire, move |event| _ = sender.send(event))?;
        let mut first = None;
        let end = loop {
            match events.recv_timeout(LONGEST_WAIT.saturating_sub(started.elapsed())) {
                Ok(Event::Progress(_)) => _ = first.get_or_insert_with(|| started.elapsed()),
                Ok(Event::Done(text)) => break Ok(text),
                Ok(Event::Failed(problem)) => break Err(problem),
                Ok(Event::Drawn(_)) => break Err(Problem::Unusable),
                Err(_) => break Err(Problem::CutOff),
            }
        };
        let seconds = started.elapsed().as_secs_f64();
        drop(running);
        let problem = match end {
            Ok(text) => {
                let _ = std::fs::write(folder.join(format!("{:02}.txt", index + 1)), text);
                None
            }
            Err(problem @ (Problem::KeyRefused | Problem::Offline | Problem::Status(_))) => {
                return Err(problem);
            }
            Err(problem) => Some(problem.to_string()),
        };
        Ok(json!({
            "wish": wish,
            "seconds": seconds,
            "seconds_until_first_text": first.map(|time| time.as_secs_f64()),
            "problem": problem,
        }))
    }
}

fn spent(account: &Account) -> u64 {
    account.view().map_or(0, |view| view.spent)
}
