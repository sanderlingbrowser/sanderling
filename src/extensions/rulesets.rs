//! Which of an extension's rules for requests are in use: those from its files that are switched
//! on, and those it has added itself. See `rules.rs` for how they are carried out.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::UNIX_EPOCH;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::value::{RawValue, to_raw_value};
use serde_json::{Value, json};

use super::manifest::{Extension, resolve};
use super::rules::{RuleSet, Rules, regex};
use super::storage::{Items, Limits, StorageArea, write_whole};

/// As in Chrome.
const MAX_STATIC_RULES: usize = 330_000;
const MAX_ADDED_RULES: usize = 30_000;
const MAX_DISABLED_RULES: usize = 5_000;

pub struct RuleSets {
    extension: Arc<Extension>,
    rules: Arc<Rules>,
    /// The ids of those from files.
    enabled: BTreeSet<String>,
    /// Single rules from files that are switched off, by the ids of the files.
    disabled: Disabled,
    dynamic: Added,
    session: Added,
    /// Whether the button shows how many requests were blocked.
    pub shows_count: bool,
    /// Keeps all of the above but the session's.
    saved: StorageArea,
    /// For compiled rules.
    folder: PathBuf,
}

/// Rules that the extension has added, by id. They stay as JSON text: there can be thousands, and
/// they are only read when the extension asks for them or changes them.
type Added = BTreeMap<u32, Arc<RawValue>>;

type Disabled = BTreeMap<String, BTreeSet<u32>>;

type Answer = Result<Option<Value>, String>;

impl RuleSets {
    /// Reads the rules on other threads. Requests wait for them.
    pub fn new(
        extension: Arc<Extension>,
        rules: Arc<Rules>,
        folder: &Path,
    ) -> Result<Self, Box<dyn Error>> {
        let mut saved = StorageArea::open(folder.join("rules.json"), Limits::default())
            .map_err(|error| format!("the extension's rules cannot be read: {error}"))?;
        let items = saved.items()?;
        // A new version starts with the files that its manifest says.
        let is_same_version = load::<String>(&items, "version") == extension.version;
        let enabled = if is_same_version {
            load(&items, "enabled")
        } else {
            save(&mut saved, "version", &extension.version);
            let sets = extension.rule_files.iter();
            let enabled: BTreeSet<_> = sets.filter(|f| f.enabled).map(|f| f.id.clone()).collect();
            save(&mut saved, "enabled", &enabled);
            save(&mut saved, "disabled", &Disabled::new());
            enabled
        };
        let dynamic = by_id(load(&items, "dynamic"))?;
        let disabled: Disabled = if is_same_version {
            load(&items, "disabled")
        } else {
            Disabled::new()
        };

        rules.add(extension.clone());
        for file in &enabled {
            rules.begin_loading();
            let (extension, rules, file) = (extension.clone(), rules.clone(), file.clone());
            let folder = folder.to_owned();
            let disabled = disabled.get(&file).cloned().unwrap_or_default();
            thread::spawn(move || {
                match read(&extension, &file, &disabled, &folder) {
                    Ok(set) => rules.change(&extension.id, |rules| {
                        rules.files.insert(file, Arc::new(set));
                    }),
                    Err(error) => eprintln!("sanderling: {}: {error}", extension.name),
                }
                rules.end_loading();
            });
        }
        match compile(&dynamic) {
            Ok(set) => rules.change(&extension.id, |rules| rules.dynamic = set),
            Err(error) => eprintln!("sanderling: {}: {error}", extension.name),
        }
        Ok(Self {
            dynamic,
            session: BTreeMap::new(),
            shows_count: load(&items, "shows_count"),
            extension,
            rules,
            enabled,
            disabled,
            saved,
            folder: folder.to_owned(),
        })
    }

    /// Carries out `chrome.declarativeNetRequest.{name}(details)`.
    pub fn call(&mut self, name: &str, details: &Value) -> Answer {
        match name {
            "getDynamicRules" => wanted(&self.dynamic, details).map(Some),
            "getSessionRules" => wanted(&self.session, details).map(Some),
            "updateDynamicRules" => {
                let (new, set) = updated(&self.dynamic, details)?;
                self.dynamic = new;
                self.rules
                    .change(&self.extension.id, |rules| rules.dynamic = set);
                let rules: Vec<&RawValue> = self.dynamic.values().map(|rule| &**rule).collect();
                save(&mut self.saved, "dynamic", &rules);
                Ok(None)
            }
            "updateSessionRules" => {
                let (new, set) = updated(&self.session, details)?;
                self.session = new;
                self.rules
                    .change(&self.extension.id, |rules| rules.session = set);
                Ok(None)
            }
            "getEnabledRulesets" => Ok(Some(json!(self.enabled))),
            "updateEnabledRulesets" => self.update_enabled(details),
            "getDisabledRuleIds" => {
                let id = details["rulesetId"].as_str().unwrap_or_default();
                self.check_file(id)?;
                let none = BTreeSet::new();
                Ok(Some(json!(self.disabled.get(id).unwrap_or(&none))))
            }
            "updateStaticRules" => self.update_disabled(details),
            "getAvailableStaticRuleCount" => {
                let used = self.rules.count_from_files(&self.extension.id);
                Ok(Some(json!(MAX_STATIC_RULES.saturating_sub(used))))
            }
            "isRegexSupported" => {
                let text = details["regex"].as_str().unwrap_or_default();
                let is_case_sensitive = details["isCaseSensitive"].as_bool().unwrap_or(true);
                Ok(Some(match regex(text, is_case_sensitive) {
                    Ok(_) => json!({ "isSupported": true }),
                    Err(regex::Error::CompiledTooBig(_)) => {
                        json!({ "isSupported": false, "reason": "memoryLimitExceeded" })
                    }
                    Err(_) => json!({ "isSupported": false, "reason": "syntaxError" }),
                }))
            }
            "setExtensionActionOptions" => {
                if let Some(shows_count) = details["displayActionCountAsBadgeText"].as_bool() {
                    self.shows_count = shows_count;
                    save(&mut self.saved, "shows_count", &shows_count);
                }
                Ok(None)
            }
            // Which rules were used is not kept.
            "getMatchedRules" => Ok(Some(json!({ "rulesMatchedInfo": [] }))),
            _ => Err(format!(
                "Sanderling does not support chrome.declarativeNetRequest.{name} yet."
            )),
        }
    }

    fn check_file(&self, id: &str) -> Result<(), String> {
        let is_known = self.extension.rule_files.iter().any(|file| file.id == id);
        (is_known.then_some(())).ok_or_else(|| format!("Invalid ruleset id: {id}."))
    }

    /// Switches single rules from a file off or on.
    fn update_disabled(&mut self, details: &Value) -> Answer {
        let file = details["rulesetId"].as_str().unwrap_or_default();
        self.check_file(file)?;
        let mut all = self.disabled.clone();
        let ids = all.entry(file.to_owned()).or_default();
        // As in Chrome, an id in both lists ends up switched off.
        for id in Vec::<u32>::deserialize_or_empty(&details["enableRuleIds"])? {
            ids.remove(&id);
        }
        ids.extend(Vec::<u32>::deserialize_or_empty(
            &details["disableRuleIds"],
        )?);
        let ids = ids.clone();
        if all.get(file) == self.disabled.get(file)
            || ids.is_empty() && !self.disabled.contains_key(file)
        {
            return Ok(None);
        }
        all.retain(|_, ids| !ids.is_empty());
        if all.values().map(BTreeSet::len).sum::<usize>() > MAX_DISABLED_RULES {
            return Err(
                "The number of disabled static rules exceeds the disabled rule count limit.".into(),
            );
        }
        if self.enabled.contains(file) {
            let set = Arc::new(read(&self.extension, file, &ids, &self.folder)?);
            self.rules.change(&self.extension.id, |rules| {
                rules.files.insert(file.to_owned(), set);
            });
        }
        self.disabled = all;
        save(&mut self.saved, "disabled", &self.disabled);
        Ok(None)
    }

    fn update_enabled(&mut self, details: &Value) -> Answer {
        let ids = |name: &str| -> Result<BTreeSet<String>, String> {
            BTreeSet::deserialize_or_empty(&details[name])
        };
        let mut enabled = self.enabled.clone();
        enabled.retain({
            let disable = ids("disableRulesetIds")?;
            move |id| !disable.contains(id)
        });
        enabled.extend(ids("enableRulesetIds")?);

        let none = BTreeSet::new();
        let new: Vec<&String> = enabled.difference(&self.enabled).collect();
        let read: Vec<_> = thread::scope(|scope| {
            let (extension, folder) = (&self.extension, &self.folder);
            let threads: Vec<_> = new
                .into_iter()
                .map(|id| {
                    let disabled = self.disabled.get(id).unwrap_or(&none);
                    (
                        id,
                        scope.spawn(move || read(extension, id, disabled, folder)),
                    )
                })
                .collect();
            threads
                .into_iter()
                .map(|(id, thread)| {
                    let set = thread.join().map_err(|_| "reading failed".to_owned())??;
                    Ok::<_, String>((id.clone(), Arc::new(set)))
                })
                .collect::<Result<_, _>>()
        })?;
        self.rules.change(&self.extension.id, |rules| {
            rules.files.retain(|id, _| enabled.contains(id));
            rules.files.extend(read);
        });
        self.enabled = enabled;
        save(&mut self.saved, "enabled", &self.enabled);
        Ok(None)
    }
}

trait OrEmpty: Sized {
    fn deserialize_or_empty(value: &Value) -> Result<Self, String>;
}

impl<T: Default + DeserializeOwned> OrEmpty for T {
    fn deserialize_or_empty(value: &Value) -> Result<Self, String> {
        if value.is_null() {
            return Ok(Self::default());
        }
        T::deserialize(value).map_err(|error| error.to_string())
    }
}

/// Reads the rules from a file of the extension, or from what was made of it before, without those
/// that are switched off.
fn read(
    extension: &Extension,
    id: &str,
    disabled: &BTreeSet<u32>,
    folder: &Path,
) -> Result<RuleSet, String> {
    let file = extension.rule_files.iter().find(|file| file.id == id);
    let file = file.ok_or_else(|| format!("Invalid ruleset id: {id}."))?;
    let path = resolve(&extension.folder, file.path.trim_start_matches('/'))
        .map_err(|error| format!("{}: {error}", file.path))?;
    // The compiled form has the time and size of the file that it was made from, and what is
    // missing.
    let stamp = fs::metadata(&path).ok().and_then(|details| {
        let time = details.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
        let mut stamp = format!("{}-{}", time.as_nanos(), details.len());
        for id in disabled {
            stamp += &format!("-{id}");
        }
        Some(stamp + ";")
    });
    let name: String = id
        .bytes()
        .map(|byte| match byte {
            b'a'..=b'z' | b'0'..=b'9' | b'-' => char::from(byte).to_string(),
            _ => format!("_{byte:02x}"),
        })
        .collect();
    let compiled = folder.join("rules").join(name);
    if let Some(stamp) = &stamp
        && let Ok(bytes) = fs::read(&compiled)
        && let Some(bytes) = bytes.strip_prefix(stamp.as_bytes())
        && let Some(set) = RuleSet::from_bytes(bytes)
    {
        return Ok(set);
    }

    let json = fs::read(path).map_err(|error| format!("{}: {error}", file.path))?;
    let (set, left_out) =
        RuleSet::from_json(&json, disabled).map_err(|error| format!("{}: {error}", file.path))?;
    if left_out > 0 {
        eprintln!(
            "sanderling: {}: {left_out} rules of {id} are not supported yet",
            extension.name
        );
    }
    // Without it the next start is slower, and nothing else.
    if let (Some(stamp), Some(bytes)) = (stamp, set.to_bytes()) {
        let _ = write_whole(&compiled, &[stamp.as_bytes(), &bytes].concat());
    }
    Ok(set)
}

fn by_id(rules: Vec<Value>) -> Result<Added, String> {
    rules.into_iter().map(|rule| keep(&rule)).collect()
}

fn keep(rule: &Value) -> Result<(u32, Arc<RawValue>), String> {
    let id = rule["id"].as_u64().and_then(|id| u32::try_from(id).ok());
    let text = to_raw_value(rule).map_err(|error| error.to_string())?;
    Ok((id.ok_or("A rule has no valid id.")?, text.into()))
}

fn compile(rules: &Added) -> Result<Arc<RuleSet>, String> {
    let (set, _) = RuleSet::from_texts(rules.values().map(|rule| rule.get()))?;
    Ok(Arc::new(set))
}

/// All, or those with the ids that were asked for.
fn wanted(rules: &Added, filter: &Value) -> Result<Value, String> {
    let parse = |rule: &Arc<RawValue>| {
        serde_json::from_str::<Value>(rule.get()).map_err(|error| error.to_string())
    };
    match filter["ruleIds"].as_array() {
        None => rules.values().map(parse).collect(),
        Some(ids) => ids
            .iter()
            .filter_map(|id| rules.get(&u32::try_from(id.as_u64()?).ok()?))
            .map(parse)
            .collect(),
    }
}

/// Makes all of the changes, or none if one of them is wrong.
fn updated(rules: &Added, details: &Value) -> Result<(Added, Arc<RuleSet>), String> {
    let mut rules = rules.clone();
    for id in Vec::<u32>::deserialize_or_empty(&details["removeRuleIds"])? {
        rules.remove(&id);
    }
    let new = match &details["addRules"] {
        Value::Null => &[][..],
        Value::Array(new) => new,
        _ => return Err("addRules has to be an array.".into()),
    };
    for rule in new {
        let (id, text) = keep(rule)?;
        let filter = rule["condition"]["regexFilter"].as_str();
        if filter.is_some_and(|filter| regex(filter, true).is_err()) {
            return Err(format!(
                "Rule with id {id} specifies an incorrect value for the \"regexFilter\" key."
            ));
        }
        if rules.insert(id, text).is_some() {
            return Err(format!("Rule with id {id} does not have a unique ID."));
        }
    }
    if rules.len() > MAX_ADDED_RULES {
        return Err("Rule count exceeded.".into());
    }
    let set = compile(&rules)?;
    Ok((rules, set))
}

pub(super) fn load<T: Default + DeserializeOwned>(items: &Items, key: &str) -> T {
    items
        .get(key)
        .and_then(|json| serde_json::from_str(json.get()).ok())
        .unwrap_or_default()
}

pub(super) fn save(area: &mut StorageArea, key: &str, value: &impl Serialize) {
    let saved = to_raw_value(value)
        .map_err(|error| error.to_string())
        .and_then(|value| {
            let items = Items::from([(key.to_owned(), value)]);
            area.set(items, false).map(drop).map_err(str::to_owned)
        });
    if let Err(error) = saved {
        eprintln!("sanderling: could not save an extension's {key}: {error}");
    }
}
