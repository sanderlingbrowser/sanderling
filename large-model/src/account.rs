//! The key, what the user has agreed to, and what was spent. All of it is in one file, which is only
//! written encrypted. The key is read from it for each request, and is not in memory otherwise.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use sanderling_vault as vault;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use crate::reader::{self, Reader};
use crate::{
    Ask, Asker, DOLLAR, Draw, Event, Feature, Key, MOST_TEXT, MOST_TOKENS, Micros, Model, Part,
    Problem, Provider, Request, Wire, WireProblem, openai, picture,
};

/// What a month may cost, in dollars. The first is set in the beginning.
pub const LIMITS: [u64; 6] = [5, 1, 2, 10, 20, 50];
/// For a picture, in bytes.
const MOST_WORDS: usize = 4_000;
const MOST_IN_A_MINUTE: usize = 6;
const MINUTE: Duration = Duration::from_secs(60);

#[derive(Deserialize, Serialize)]
struct Stored {
    /// One of each provider.
    keys: Vec<String>,
    /// Its provider is the one that is asked.
    model: Model,
    limit: Micros,
    agreed: Vec<(Feature, Provider)>,
    /// Such as "2027-01".
    month: String,
    /// With what the answers that are not there yet can cost at most.
    spent: Micros,
}

impl Drop for Stored {
    fn drop(&mut self) {
        self.keys.zeroize();
    }
}

impl Stored {
    fn key(&self, provider: Provider) -> Option<Key> {
        let keys = self.keys.iter().filter_map(|key| Key::parse(key).ok());
        keys.into_iter().find(|key| key.provider() == provider)
    }

    fn forget(&mut self, provider: Provider) {
        for key in &mut self.keys {
            if Key::parse(key).is_ok_and(|key| key.provider() == provider) {
                key.zeroize();
            }
        }
        self.keys.retain(|key| !key.is_empty());
    }
}

/// What the settings show. The key itself is not in it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct View {
    /// Whose keys there are, and how they end.
    pub keys: Vec<(Provider, String)>,
    pub model: Model,
    pub limit: Micros,
    pub spent: Micros,
    /// For the provider that is asked now. Another one needs another yes.
    pub agreed: Vec<Feature>,
}

/// Returns why words are not for this feature, in a sentence for the user. What is sent is checked, and
/// what comes back.
pub type Policy = fn(Feature, &str) -> Result<(), String>;

pub struct Account {
    path: PathBuf,
    policy: Policy,
    /// Such as "2027-01".
    month: fn() -> String,
    /// Held while the file is read and written.
    calls: Mutex<Calls>,
}

#[derive(Default)]
struct Calls {
    is_running: bool,
    /// When the last ones began.
    times: Vec<Instant>,
}

impl Account {
    /// `path` is where its file is, or will be.
    pub fn new(path: PathBuf, policy: Policy, month: fn() -> String) -> Arc<Self> {
        Arc::new(Self {
            path,
            policy,
            month,
            calls: Mutex::default(),
        })
    }

    /// Whether a key can be kept here at all. Without a place for the vault's key it cannot.
    pub fn is_possible() -> bool {
        vault::seals()
    }

    /// None if there is no key.
    pub fn view(&self) -> Option<View> {
        let _calls = self.calls();
        let stored = self.read().ok()?;
        Some(View {
            keys: (Provider::ALL.iter())
                .filter_map(|provider| Some((*provider, stored.key(*provider)?.end())))
                .collect(),
            model: stored.model,
            limit: stored.limit,
            spent: stored.spent,
            agreed: (stored.agreed.iter())
                .filter(|(feature, provider)| *provider == feature.provider(stored.model))
                .map(|(feature, _)| *feature)
                .collect(),
        })
    }

    /// Takes the place of the one before from the same provider, which is asked from now on. What was spent stays, and so does everything else.
    pub fn set_key(&self, key: &Key) -> Result<(), Problem> {
        let _calls = self.calls();
        let text = key.expose().to_owned();
        let stored = match self.read() {
            Ok(mut stored) => {
                stored.forget(key.provider());
                stored.keys.push(text);
                if stored.model.provider() != key.provider() {
                    stored.model = key.provider().usual_model();
                }
                stored
            }
            Err(Problem::NoKey) => Stored {
                keys: vec![text],
                model: key.provider().usual_model(),
                limit: LIMITS[0] * DOLLAR,
                agreed: Vec::new(),
                month: (self.month)(),
                spent: 0,
            },
            Err(problem) => return Err(problem),
        };
        self.write(&stored)
    }

    /// Takes one key away, with what was agreed to for its provider.
    pub fn remove(&self, provider: Provider) -> Result<(), Problem> {
        let mut is_last = false;
        let result = self.change(|stored| {
            stored.forget(provider);
            stored.agreed.retain(|(_, other)| *other != provider);
            match Provider::ALL
                .iter()
                .find(|other| stored.key(**other).is_some())
            {
                Some(other) if stored.model.provider() == provider => {
                    stored.model = other.usual_model();
                }
                Some(_) => {}
                None => is_last = true,
            }
        });
        // A file that cannot be read goes too: there is nothing else in it.
        match result {
            Ok(()) if !is_last => Ok(()),
            _ => self.remove_all().map_err(|_| Problem::Locked),
        }
    }

    /// Takes everything away.
    pub fn remove_all(&self) -> io::Result<()> {
        let _calls = self.calls();
        let remove = |path: &Path| match std::fs::remove_file(path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        };
        // One that was not finished can be there too.
        let unfinished = remove(&unfinished(&self.path));
        remove(&self.path).and(unfinished)
    }

    pub fn set_model(&self, model: Model) -> Result<(), Problem> {
        let mut has_key = true;
        self.change(|stored| match stored.key(model.provider()) {
            Some(_) => stored.model = model,
            None => has_key = false,
        })?;
        if has_key { Ok(()) } else { Err(Problem::NoKey) }
    }

    /// Anybody may lower the limit. Only the user may raise it, which the browser's own window has to
    /// ask, and never a page.
    pub fn lower_limit(&self, limit: Micros) -> Result<(), Problem> {
        self.change(|stored| stored.limit = stored.limit.min(limit))
    }

    pub fn raise_limit(&self, limit: Micros) -> Result<(), Problem> {
        self.change(|stored| stored.limit = stored.limit.max(limit))
    }

    /// As with the limit, only the browser's own window may ask for it.
    pub fn agree(&self, feature: Feature, provider: Provider) -> Result<(), Problem> {
        self.change(|stored| {
            let new = (feature, provider);
            if !stored.agreed.contains(&new) {
                stored.agreed.push(new);
            }
        })
    }

    pub fn turn_off(&self, feature: Feature) -> Result<(), Problem> {
        self.change(|stored| stored.agreed.retain(|(other, _)| *other != feature))
    }

    /// The most that this can cost with the model of now.
    pub fn highest_cost(&self, ask: &Ask) -> Result<Micros, Problem> {
        let stored = self.read()?;
        let body = stored.model.provider().body(ask, stored.model);
        Ok((stored.model).highest_cost(body.len(), ask.longest_answer, &stored.month))
    }

    /// Sends a question, if everything allows that. Dropping what this returns cancels it. `on_event`
    /// is called on another thread, and the last event is `Done` or `Failed`.
    pub fn ask(
        self: &Arc<Self>,
        ask: &Ask,
        wire: &dyn Wire,
        on_event: impl FnMut(Event) + Send + 'static,
    ) -> Result<Running, Problem> {
        if ask.is_private {
            return Err(Problem::Private);
        }
        if ask.by != Asker::Person {
            return Err(Problem::NotAgreed);
        }
        if ask.feature.draws() {
            return Err(Problem::NotAgreed);
        }
        let schema = ask.schema.map_or(0, |schema| schema.to_string().len());
        let text = ask.instructions.len() + ask.words.len() + ask.page_text.map_or(0, str::len);
        if ask.words.trim().is_empty()
            || text.max(schema) > MOST_TEXT
            || !(1..=MOST_TOKENS).contains(&ask.longest_answer)
        {
            return Err(Problem::TooLong);
        }
        for text in std::iter::once(ask.words).chain(ask.page_text) {
            (self.policy)(ask.feature, text).map_err(Problem::NotWanted)?;
        }
        self.start(ask.feature, wire, on_event, |stored, key| {
            let model = stored.model;
            let body = model.provider().body(ask, model);
            let most = model.highest_cost(body.len(), ask.longest_answer, &stored.month);
            let request = model.provider().request(key, body);
            (request, most, Answer::Text(model, Reader::default()))
        })
    }

    /// The same for a picture. The last event is `Drawn` or `Failed`.
    pub fn draw(
        self: &Arc<Self>,
        draw: &Draw,
        wire: &dyn Wire,
        on_event: impl FnMut(Event) + Send + 'static,
    ) -> Result<Running, Problem> {
        if draw.is_private {
            return Err(Problem::Private);
        }
        if draw.by != Asker::Person || !draw.feature.draws() {
            return Err(Problem::NotAgreed);
        }
        if draw.words.trim().is_empty() || draw.words.len() > MOST_WORDS {
            return Err(Problem::TooLong);
        }
        (self.policy)(draw.feature, draw.words).map_err(Problem::NotWanted)?;
        self.start(draw.feature, wire, on_event, |_, key| {
            let body = picture::body(draw.words);
            let most = picture::highest_cost(body.len());
            let request = openai::draw_request(key, body);
            (request, most, Answer::Picture(picture::Reader::default()))
        })
    }

    /// `write` says what to send with this key, what it costs at the most, and how to read the answer.
    fn start(
        self: &Arc<Self>,
        feature: Feature,
        wire: &dyn Wire,
        mut on_event: impl FnMut(Event) + Send + 'static,
        write: impl FnOnce(&Stored, &Key) -> (Request, Micros, Answer),
    ) -> Result<Running, Problem> {
        let mut calls = self.calls();
        calls.times.retain(|time| time.elapsed() < MINUTE);
        let mut stored = self.read()?;
        let provider = feature.provider(stored.model);
        let key = stored.key(provider).ok_or(Problem::NoKey)?;
        if !stored.agreed.contains(&(feature, provider)) {
            return Err(Problem::NotAgreed);
        }
        if calls.is_running || calls.times.len() >= MOST_IN_A_MINUTE {
            return Err(Problem::Busy);
        }
        let (request, reserved, answer) = write(&stored, &key);
        if stored.spent.saturating_add(reserved) > stored.limit {
            return Err(Problem::Limit);
        }
        stored.spent += reserved;
        // Before sending, so that the sum is right whatever happens.
        self.write(&stored)?;
        calls.is_running = true;
        calls.times.push(Instant::now());
        drop(calls);

        let call = Arc::new(Mutex::new(Call {
            account: self.clone(),
            feature,
            month: stored.month.clone(),
            reserved,
            is_over: false,
            answer,
        }));
        let of_wire = call.clone();
        let on_part = move |part| {
            // The call is not locked any more when others hear of it.
            let event = lock(&of_wire).hear(part);
            if let Some(event) = event {
                on_event(event);
            }
        };
        let connection = wire.send(request, Box::new(on_part));
        Ok(Running {
            call,
            _connection: connection,
        })
    }

    fn calls(&self) -> MutexGuard<'_, Calls> {
        lock(&self.calls)
    }

    fn change(&self, change: impl FnOnce(&mut Stored)) -> Result<(), Problem> {
        let _calls = self.calls();
        let mut stored = self.read()?;
        change(&mut stored);
        self.write(&stored)
    }

    fn read(&self) -> Result<Stored, Problem> {
        let sealed = match std::fs::read(&self.path) {
            Ok(sealed) => sealed,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(Problem::NoKey),
            Err(_) => return Err(Problem::Locked),
        };
        // Nobody but the browser writes it, and it always encrypts.
        if !vault::is_sealed(&sealed) {
            return Err(Problem::NoKey);
        }
        let text = match vault::open(sealed) {
            Ok(text) => Zeroizing::new(text),
            Err(vault::Failure::Locked) => return Err(Problem::Locked),
            Err(vault::Failure::Lost) => return Err(Problem::NoKey),
        };
        let mut stored: Stored = serde_json::from_slice(&text).map_err(|_| Problem::NoKey)?;
        let month = (self.month)();
        if stored.month != month {
            stored.month = month;
            stored.spent = 0;
        }
        Ok(stored)
    }

    fn write(&self, stored: &Stored) -> Result<(), Problem> {
        // Large enough from the start: one that grows leaves pieces of the key behind.
        let mut text = Zeroizing::new(Vec::with_capacity(4096));
        serde_json::to_writer(&mut *text, stored).map_err(|_| Problem::Locked)?;
        let write = |text: &[u8]| {
            let sealed = vault::seal(text)?;
            if !vault::is_sealed(&sealed) {
                return Err(io::Error::other("there is no key to encrypt it with"));
            }
            write_whole(&self.path, &sealed)
        };
        write(&text).map_err(|_| Problem::Locked)
    }
}

fn unfinished(path: &Path) -> PathBuf {
    path.with_extension("new")
}

fn write_whole(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use io::Write;
    let new = unfinished(path);
    // One that is there could have other rights.
    let _ = std::fs::remove_file(&new);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&new)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(new, path)
}

struct Call {
    account: Arc<Account>,
    feature: Feature,
    month: String,
    reserved: Micros,
    is_over: bool,
    answer: Answer,
}

/// What has come of it.
enum Answer {
    Text(Model, Reader),
    Picture(picture::Reader),
}

impl Call {
    fn hear(&mut self, part: Part) -> Option<Event> {
        if self.is_over {
            return None;
        }
        let problem = match part {
            Part::Status(200) => return None,
            // Nobody pays for these.
            Part::Status(status) => {
                self.end(Some(0));
                return Some(Event::Failed(reader::problem(status)));
            }
            Part::Bytes(bytes) => {
                let (model, reader) = match &mut self.answer {
                    Answer::Text(model, reader) => (*model, reader),
                    Answer::Picture(reader) => {
                        let problem = reader.feed(&bytes).err()?;
                        self.end(None);
                        return Some(Event::Failed(problem));
                    }
                };
                let has_more = reader.feed(&bytes);
                let Some(result) = reader.take_result() else {
                    return has_more.then(|| Event::Progress(reader.length()));
                };
                let usage = reader.usage();
                self.end(
                    usage.map(|usage| model.cost(usage.tokens_in, usage.tokens_out, &self.month)),
                );
                let policy = self.account.policy;
                let result = result.and_then(|text| match policy(self.feature, &words_in(&text)) {
                    Ok(()) => Ok(text),
                    Err(_) => Err(Problem::Unusable),
                });
                return Some(result.map_or_else(Event::Failed, Event::Done));
            }
            Part::End(Ok(())) if let Answer::Picture(reader) = &mut self.answer => {
                let (file, cost) = reader.finish();
                self.end(cost);
                return Some(file.map_or_else(Event::Failed, Event::Drawn));
            }
            Part::End(result) => result.err().unwrap_or(WireProblem::Broken),
        };
        let is_sent = problem == WireProblem::Broken;
        self.end((!is_sent).then_some(0));
        Some(Event::Failed(problem.into()))
    }

    /// Puts the real costs in the place of the highest possible ones. None if they are not known:
    /// then it stays with those, because what was canceled costs something too.
    fn end(&mut self, cost: Option<Micros>) {
        if std::mem::replace(&mut self.is_over, true) {
            return;
        }
        if let Some(cost) = cost {
            let (month, reserved) = (&self.month, self.reserved);
            let _ = self.account.change(|stored| {
                // At the turn of a month it has gone with the old sum.
                if stored.month == *month {
                    stored.spent = stored.spent.saturating_sub(reserved).saturating_add(cost);
                }
            });
        }
        self.account.calls().is_running = false;
    }
}

/// What people can read in an answer. Numbers and colours would look like words to a policy that knows
/// how people write words with digits.
fn words_in(answer: &str) -> String {
    let is_between = |letter: char| letter.is_whitespace() || "\"',:;[]{}()=".contains(letter);
    let is_color = |word: &str| {
        let digits = word.strip_prefix('#').unwrap_or_default();
        (3..=8).contains(&digits.len()) && digits.bytes().all(|byte| byte.is_ascii_hexdigit())
    };
    let words = answer
        .split(is_between)
        .filter(|word| !word.is_empty() && !is_color(word) && word.parse::<f64>().is_err());
    words.collect::<Vec<_>>().join(" ")
}

/// A question that is being answered. Dropping it cancels that.
#[must_use]
pub struct Running {
    call: Arc<Mutex<Call>>,
    _connection: Box<dyn Send>,
}

impl Drop for Running {
    fn drop(&mut self) {
        lock(&self.call).end(None);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    #[test]
    fn words_in_answers() {
        let answer = r##"{"name":"Red wheel","at":[-1.5,2,3e4],"color":"#5e1e55","big":true}"##;
        assert_eq!(super::words_in(answer), "name Red wheel at color big true");
        assert_eq!(super::words_in("ball 0.5 #fff 5hoe"), "ball 5hoe");
    }
}
