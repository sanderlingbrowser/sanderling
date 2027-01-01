//! `chrome.scripting`: content scripts that an extension adds to those in its manifest, and
//! scripts and styles for pages that are already open.

use std::collections::BTreeMap;
use std::error::Error;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use servo::user_contents::UserStyleSheet;
use servo::{UserContentManager, UserScript};

use super::manifest::{
    ContentScript, Extension, ManifestContentScript, ScriptPlace, SourceFile, parse_patterns,
    read_sources,
};
use super::rulesets::{load, save};
use super::storage::{Limits, StorageArea};

/// Whose scripts they are.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Origin {
    /// Files of the extension's own, for `chrome.scripting`.
    Extension,
    /// The user's, for `chrome.userScripts`.
    User,
}

/// The settings of a world for the user's scripts.
#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
struct World {
    messaging: bool,
}

/// The content scripts that an extension has added.
pub struct Registered {
    extension: Arc<Extension>,
    origin: Origin,
    /// By their ids. The usual one has none.
    worlds: BTreeMap<String, World>,
    scripts: Vec<Script>,
    /// Keeps those that are to outlast the browser.
    saved: StorageArea,
}

struct Script {
    id: String,
    /// As the extension wrote it.
    details: Value,
    /// Once pages get it.
    content: Content,
}

/// Scripts and stylesheets as the engine has them.
#[derive(Default)]
pub struct Content {
    pub scripts: Vec<Rc<UserScript>>,
    pub stylesheets: Vec<Rc<UserStyleSheet>>,
}

/// Turns a content script into what the engine takes.
pub type Prepare<'a> = &'a dyn Fn(&ContentScript) -> Result<Content, String>;

impl Content {
    /// Sanderling: appends this script's resources to caller-owned buffers for a single batched
    /// `UserContentManager::add_all` IPC.
    pub fn extend_into(
        &self,
        scripts: &mut Vec<Rc<UserScript>>,
        stylesheets: &mut Vec<Rc<UserStyleSheet>>,
    ) {
        scripts.extend(self.scripts.iter().cloned());
        stylesheets.extend(self.stylesheets.iter().cloned());
    }

    pub fn remove_from(&self, manager: &UserContentManager) {
        for sheet in &self.stylesheets {
            manager.remove_stylesheet(sheet.clone());
        }
        for script in &self.scripts {
            manager.remove_script(script.clone());
        }
    }
}

impl Registered {
    /// With what was registered when the browser last ran.
    pub fn new(
        extension: Arc<Extension>,
        folder: &Path,
        origin: Origin,
    ) -> Result<Self, Box<dyn Error>> {
        let file = match origin {
            Origin::Extension => "scripts.json",
            Origin::User => "user-scripts.json",
        };
        let mut saved = StorageArea::open(folder.join(file), Limits::default())
            .map_err(|error| format!("the extension's scripts cannot be read: {error}"))?;
        let items = saved.items()?;
        // A new version registers them again.
        let details: Vec<Value> = if load::<String>(&items, "version") == extension.version {
            load(&items, "scripts")
        } else {
            save(&mut saved, "version", &extension.version);
            Vec::new()
        };
        let scripts = details
            .into_iter()
            .map(|details| Script {
                id: details["id"].as_str().unwrap_or_default().to_owned(),
                details,
                content: Content::default(),
            })
            .collect();
        Ok(Self {
            extension,
            origin,
            worlds: load(&items, "worlds"),
            scripts,
            saved,
        })
    }

    /// Sanderling: prepares registered scripts into caller-owned buffers so startup and permission
    /// changes can install everything in one `UserContentManager::add_all` IPC.
    pub fn collect_install(
        &mut self,
        manager: &UserContentManager,
        prepare: Prepare,
        scripts: &mut Vec<Rc<UserScript>>,
        stylesheets: &mut Vec<Rc<UserStyleSheet>>,
    ) {
        let permission = match self.origin {
            Origin::Extension => "scripting",
            Origin::User => "userScripts",
        };
        if !self.extension.has_permission(permission) {
            return self.uninstall(manager);
        }
        for index in 0..self.scripts.len() {
            let details = self.scripts[index].details.clone();
            match self.prepare(details, prepare) {
                Ok(script) => {
                    script.content.extend_into(scripts, stylesheets);
                    self.scripts[index].content.remove_from(manager);
                    self.scripts[index] = script;
                }
                Err(error) => eprintln!("sanderling: {}: {error}", self.extension.name),
            }
        }
    }

    /// Adds all of them, in place of those that it has added before. None while the extension does
    /// not have the permission.
    pub fn install(&mut self, manager: &UserContentManager, prepare: Prepare) {
        let mut scripts = Vec::new();
        let mut stylesheets = Vec::new();
        self.collect_install(manager, prepare, &mut scripts, &mut stylesheets);
        if !scripts.is_empty() || !stylesheets.is_empty() {
            manager.add_all(scripts, stylesheets);
        }
    }

    /// Takes all of them back from pages that open from now on.
    pub fn uninstall(&mut self, manager: &UserContentManager) {
        for script in &mut self.scripts {
            std::mem::take(&mut script.content).remove_from(manager);
        }
    }

    /// Carries out `chrome.scripting.{name}(argument)` for the functions about registered
    /// scripts.
    pub fn call(
        &mut self,
        name: &str,
        argument: &Value,
        manager: &UserContentManager,
        prepare: Prepare,
    ) -> Result<Option<Value>, String> {
        let ids = argument["ids"].as_array();
        let is_wanted = |script: &Script| {
            ids.is_none_or(|ids| ids.iter().any(|id| id.as_str() == Some(&script.id)))
        };
        match name {
            "getRegisteredContentScripts" | "getScripts" => {
                let wanted = self.scripts.iter().filter(|script| is_wanted(script));
                return Ok(Some(
                    wanted
                        .map(|script| self.with_defaults(&script.details))
                        .collect(),
                ));
            }
            "registerContentScripts" | "register" => {
                let mut new: Vec<Script> = Vec::new();
                for details in argument.as_array().into_iter().flatten() {
                    let script = self.prepare(details.clone(), prepare)?;
                    let mut others = self.scripts.iter().chain(&new);
                    if others.any(|other| other.id == script.id) {
                        return Err(format!("Duplicate script ID '{}'", script.id));
                    }
                    new.push(script);
                }
                let mut scripts = Vec::new();
                let mut stylesheets = Vec::new();
                for script in &new {
                    script.content.extend_into(&mut scripts, &mut stylesheets);
                }
                if !scripts.is_empty() || !stylesheets.is_empty() {
                    manager.add_all(scripts, stylesheets);
                }
                self.scripts.extend(new);
            }
            "updateContentScripts" | "update" => {
                let mut new = Vec::new();
                for changes in argument.as_array().into_iter().flatten() {
                    let index = self
                        .scripts
                        .iter()
                        .position(|script| changes["id"].as_str() == Some(&script.id))
                        .ok_or_else(|| format!("Nonexistent script ID {}", changes["id"]))?;
                    let mut details = self.scripts[index].details.clone();
                    if let (Value::Object(details), Value::Object(changes)) =
                        (&mut details, changes.clone())
                    {
                        details.extend(changes);
                    }
                    new.push((index, self.prepare(details, prepare)?));
                }
                let mut scripts = Vec::new();
                let mut stylesheets = Vec::new();
                for (index, script) in new {
                    self.scripts[index].content.remove_from(manager);
                    script.content.extend_into(&mut scripts, &mut stylesheets);
                    self.scripts[index] = script;
                }
                if !scripts.is_empty() || !stylesheets.is_empty() {
                    manager.add_all(scripts, stylesheets);
                }
            }
            "unregisterContentScripts" | "unregister" => {
                for id in ids.into_iter().flatten() {
                    if !self.scripts.iter().any(|s| id.as_str() == Some(&s.id)) {
                        return Err(format!("Nonexistent script ID {id}"));
                    }
                }
                self.scripts.retain(|script| {
                    if is_wanted(script) {
                        script.content.remove_from(manager);
                    }
                    !is_wanted(script)
                });
            }
            "configureWorld" => {
                let id = argument["worldId"].as_str().unwrap_or_default();
                let world = World::deserialize(argument).map_err(|error| error.to_string())?;
                self.worlds.insert(id.to_owned(), world);
                self.worlds_changed(manager, prepare);
            }
            "resetWorldConfiguration" => {
                self.worlds.remove(argument.as_str().unwrap_or_default());
                self.worlds_changed(manager, prepare);
            }
            "getWorldConfigurations" => {
                let describe = |(id, world): (&String, &World)| json!({ "worldId": id, "messaging": world.messaging });
                return Ok(Some(self.worlds.iter().map(describe).collect()));
            }
            _ => {
                return Err(format!(
                    "Sanderling does not support chrome.scripting.{name} yet."
                ));
            }
        }
        let kept: Vec<&Value> = self
            .scripts
            .iter()
            .map(|script| &script.details)
            .filter(|details| details["persistAcrossSessions"] != false)
            .collect();
        save(&mut self.saved, "scripts", &kept);
        Ok(None)
    }

    /// Whether scripts in one of the worlds for the user's can send messages.
    pub fn can_send(&self, world: &str) -> bool {
        self.worlds.get(world).is_some_and(|world| world.messaging)
    }

    fn worlds_changed(&mut self, manager: &UserContentManager, prepare: Prepare) {
        save(&mut self.saved, "worlds", &self.worlds);
        self.install(manager, prepare);
    }

    fn prepare(&self, details: Value, prepare: Prepare) -> Result<Script, String> {
        let id = details["id"].as_str().filter(|id| !id.is_empty());
        let id = id.ok_or("The script has no ID.")?.to_owned();
        let origins = self.extension.access().origins;
        let content = self
            .read(&details)
            .and_then(|mut script| {
                // Only those in the manifest can name sites that the extension has no permission for.
                let sites = parse_patterns(&origins).map_err(|error| error.to_string())?;
                script.filter.sites = Some(sites);
                prepare(&script)
            })
            .map_err(|error| format!("Script with ID '{id}': {error}"))?;
        Ok(Script {
            id,
            details,
            content,
        })
    }
}

impl Registered {
    fn read(&self, details: &Value) -> Result<ContentScript, String> {
        let extension = &self.extension;
        let mut details = details.clone();
        let user_place = match self.origin {
            Origin::Extension => None,
            Origin::User if details["world"] == "MAIN" => Some(ScriptPlace::Page),
            Origin::User => {
                let id = details["worldId"].as_str().unwrap_or_default().to_owned();
                let can_send = self.can_send(&id);
                Some(ScriptPlace::User { id, can_send })
            }
        };
        let mut code = Vec::new();
        if user_place.is_some() {
            let sources = Option::<Vec<Source>>::deserialize(details["js"].take());
            for source in sources
                .map_err(|error| error.to_string())?
                .unwrap_or_default()
            {
                code.extend(source.read(extension)?);
            }
            // What follows takes only files.
            details["js"] = json!([]);
            details["world"] = json!("MAIN");
            if details["matches"].is_null() {
                details["matches"] = json!([]);
            }
        }
        let mut script = ManifestContentScript::deserialize(&details)
            .map_err(|error| error.to_string())?
            .load(&extension.folder, &extension.messages)
            .map_err(|error| error.to_string())?;
        if let Some(place) = user_place {
            script.js = code;
            script.place = place;
            script.filter.globs_are_enough = true;
        }
        Ok(script)
    }

    fn with_defaults(&self, details: &Value) -> Value {
        let mut all = match self.origin {
            Origin::Extension => json!({
                "allFrames": false,
                "matchOriginAsFallback": false,
                "persistAcrossSessions": true,
                "runAt": "document_idle",
                "world": "ISOLATED",
            }),
            Origin::User => json!({
                "allFrames": false,
                "runAt": "document_idle",
                "world": "USER_SCRIPT",
            }),
        };
        if let (Value::Object(all), Value::Object(details)) = (&mut all, details.clone()) {
            all.extend(details);
        }
        all
    }
}

/// The frames that a script or style is for.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Target {
    pub tab_id: u64,
    pub frame_ids: Option<Vec<u64>>,
    pub document_ids: Option<Vec<String>>,
    #[serde(default)]
    pub all_frames: bool,
    /// The world for `chrome.userScripts`, by the session's number.
    #[serde(skip)]
    pub user_world: Option<usize>,
}

impl Target {
    pub fn is_only_top(&self) -> bool {
        !self.all_frames
            && self.document_ids.is_none()
            && self.frame_ids.as_deref().is_none_or(|ids| ids == [0])
    }
}

#[derive(Deserialize)]
struct Injection {
    target: Target,
    #[serde(default)]
    files: Vec<String>,
    /// The function's source, from `api.js`.
    func: Option<String>,
    #[serde(default)]
    args: Vec<Value>,
    /// From `chrome.tabs.executeScript`.
    code: Option<String>,
    css: Option<String>,
    #[serde(default)]
    world: Option<String>,
}

/// The argument of `chrome.userScripts.execute`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UserInjection {
    target: Target,
    js: Vec<Source>,
    #[serde(default)]
    world: Option<String>,
    #[serde(default)]
    world_id: String,
}

#[derive(Deserialize)]
struct Source {
    file: Option<String>,
    code: Option<String>,
}

impl Source {
    fn read(self, extension: &Extension) -> Result<Vec<SourceFile>, String> {
        match (self.file, self.code) {
            (Some(file), None) => {
                read_sources(&extension.folder, &[file]).map_err(|error| error.to_string())
            }
            (None, Some(text)) => Ok(vec![SourceFile {
                name: "user-script".into(),
                text,
            }]),
            _ => Err("Each script needs either a file or code.".into()),
        }
    }
}

/// What `api.js` in the page is to do for `executeScript`, `insertCSS` or `removeCSS`.
pub fn injection(
    extension: &Extension,
    name: &str,
    details: &Value,
) -> Result<(Target, Value), String> {
    let injection = Injection::deserialize(details).map_err(|error| error.to_string())?;
    // Older ones have `chrome.tabs.executeScript`, which needs access to the site only.
    if extension.manifest_version > 2 {
        if !extension.has_permission("scripting") {
            return Err("The extension does not have the scripting permission.".into());
        }
        if injection.code.is_some() {
            return Err("Only files and functions can be run.".into());
        }
    }
    let files = read_sources(&extension.folder, &injection.files)
        .map_err(|error| format!("Could not load file: {error}"))?;
    let mut task = json!({
        "action": name,
        "inPage": injection.world.as_deref() == Some("MAIN"),
    });
    if name == "executeScript" {
        task["scripts"] = match (injection.func, injection.code) {
            (Some(func), _) => json!([{ "func": func, "args": injection.args }]),
            (None, Some(code)) => json!([{ "text": code }]),
            (None, None) => files
                .into_iter()
                .map(|file| {
                    let url = extension.url(&file.name).map(String::from);
                    json!({ "text": file.text, "name": url })
                })
                .collect(),
        };
    } else {
        let css: String = files.into_iter().map(|file| file.text).collect();
        task["css"] = json!(injection.css.unwrap_or(css));
    }
    Ok((injection.target, task))
}

/// The same for `chrome.userScripts.execute`, with the name of the world. None for the page's own.
pub fn user_injection(
    extension: &Extension,
    details: &Value,
) -> Result<(Target, Value, Option<String>), String> {
    let injection = UserInjection::deserialize(details).map_err(|error| error.to_string())?;
    let in_page = injection.world.as_deref() == Some("MAIN");
    let mut scripts = Vec::new();
    for source in injection.js {
        for file in source.read(extension)? {
            scripts.push(
                json!({ "text": file.text, "name": extension.url(&file.name).map(String::from) }),
            );
        }
    }
    let task = json!({ "action": "executeScript", "inPage": in_page, "scripts": scripts });
    let world = (!in_page).then_some(injection.world_id);
    Ok((injection.target, task, world))
}
