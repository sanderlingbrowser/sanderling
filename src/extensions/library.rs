//! The extensions that the user has: which are switched on, and where their files are.
//!
//! Those that were added from a file are below `programs` in the folder for extensions' data, each
//! version in a folder of its own. Others are where the user has copied them.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use base64::prelude::{BASE64_STANDARD, Engine};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::manifest::Access;
use super::package::Package;
use super::updating::{Block, Mark, Next};
use super::{Extension, Extensions, Installed, permissions, random_name};
use crate::whole_file::write as write_whole;

const LIST: &str = "installed.json";
pub(super) const PROGRAMS: &str = "programs";
/// Larger pictures are left out of the list.
const LARGEST_ICON: u64 = 256 << 10;
/// Of a name, in letters. Chrome's limit is 75.
const LONGEST_NAME: usize = 75;

#[derive(Default)]
pub(super) struct Library {
    pub(super) saved: Saved,
    /// The folders that the user has copied.
    copied: Vec<PathBuf>,
    /// Why there is nothing to change. The list must not be written over then.
    error: Option<String>,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct Saved {
    /// By id.
    pub(super) extensions: BTreeMap<String, Record>,
    /// The ids of removed extensions whose data may still be there.
    leftovers: BTreeSet<String>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Record {
    pub(super) place: Place,
    pub(super) is_on: bool,
    /// A newer version that waits until the extension has nothing to do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) next: Option<Next>,
    /// The version that wants more than this one, and that the user does not want for that.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) declined: Option<String>,
    /// Why the store has had it switched off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) blocked: Option<Block>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Place {
    /// Added from a file.
    Program {
        /// The name of the folder in `programs`.
        folder: String,
        /// Whether the id is that of a key which only its maker has.
        is_signed: bool,
        /// The browser that it was moved from.
        #[serde(default)]
        from: Option<String>,
        /// Whether the Chrome Web Store has signed it too.
        #[serde(default)]
        is_from_store: bool,
    },
    /// Copied by the user. It is only in the list while it is switched off.
    Folder(PathBuf),
}

/// Reads files that the user wants to add. It can go to another thread, because that takes a
/// while.
pub struct Opener {
    folder: PathBuf,
    language: String,
}

/// An extension that waits for the user to say yes. Dropping it deletes its files.
pub struct Candidate {
    pub(super) extension: Option<Extension>,
    pub(super) folder: PathBuf,
    pub(super) is_signed: bool,
    pub(super) is_from_store: bool,
}

/// What to ask before an extension is added.
pub struct InstallQuestion {
    pub title: String,
    pub message: String,
    pub icon: Option<PathBuf>,
}

impl Library {
    fn open(folder: &Path, copied: Vec<PathBuf>) -> Self {
        let mut library = Self {
            copied,
            ..Self::default()
        };
        match fs::read(folder.join(LIST)) {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(saved) => library.saved = saved,
                Err(error) => library.error = Some(format!("{LIST} is damaged: {error}")),
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => library.error = Some(format!("{LIST} cannot be read: {error}")),
        }
        // They become parts of paths.
        library.saved.leftovers.retain(|id| is_id(id));
        library.saved.extensions.retain(|id, record| {
            let is_name = |name: &str| name.chars().all(|c| c.is_ascii_alphanumeric());
            record.next.take_if(|next| !is_name(&next.folder));
            is_id(id) && !matches!(&record.place, Place::Program { folder, .. } if !is_name(folder))
        });
        library
    }

    /// Saves a change, or leaves everything as it was.
    pub(super) fn change(
        &mut self,
        folder: &Path,
        change: impl FnOnce(&mut Saved),
    ) -> Result<(), String> {
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        let mut saved = self.saved.clone();
        change(&mut saved);
        let text = serde_json::to_vec_pretty(&saved).map_err(|error| error.to_string())?;
        write_whole(&folder.join(LIST), &text)
            .map_err(|error| format!("The list of extensions could not be saved: {error}"))?;
        self.saved = saved;
        Ok(())
    }

    /// Whether the id of an extension is known to be that of its maker.
    pub(super) fn is_signed(&self, id: &str) -> bool {
        self.saved.extensions.get(id).is_some_and(Record::is_signed)
    }

    pub(super) fn has(&self, id: &str) -> bool {
        self.saved.extensions.contains_key(id)
    }

    /// Deletes the files of old versions and of extensions that are gone.
    fn clean_up(&self, folder: &Path) {
        if self.error.is_some() {
            return;
        }
        let used: BTreeSet<_> = self
            .saved
            .extensions
            .values()
            .flat_map(|record| {
                let now = match &record.place {
                    Place::Program { folder, .. } => Some(folder.as_str()),
                    Place::Folder(_) => None,
                };
                let next = record.next.as_ref().map(|next| next.folder.as_str());
                now.into_iter().chain(next)
            })
            .collect();
        let programs = folder.join(PROGRAMS).read_dir().into_iter().flatten();
        for program in programs.flatten() {
            if !program
                .file_name()
                .to_str()
                .is_some_and(|name| used.contains(name))
            {
                // What is in use now goes at the next start.
                let _ = fs::remove_dir_all(program.path());
            }
        }
    }
}

pub(super) fn is_id(text: &str) -> bool {
    text.len() == 32 && text.bytes().all(|byte| matches!(byte, b'a'..=b'p'))
}

impl Record {
    fn new(place: Place, is_on: bool) -> Self {
        Self {
            place,
            is_on,
            next: None,
            declined: None,
            blocked: None,
        }
    }

    pub(super) fn folder(&self, folder: &Path) -> PathBuf {
        match &self.place {
            Place::Program { folder: name, .. } => folder.join(PROGRAMS).join(name),
            Place::Folder(path) => path.clone(),
        }
    }

    pub(super) fn is_signed(&self) -> bool {
        matches!(
            self.place,
            Place::Program {
                is_signed: true,
                ..
            }
        )
    }

    /// Whether nobody can switch it on.
    pub(super) fn is_malware(&self) -> bool {
        matches!(&self.blocked, Some(block) if block.mark == Mark::Malware)
    }

    pub(super) fn is_program(&self) -> bool {
        matches!(self.place, Place::Program { .. })
    }
}

impl Opener {
    pub fn open(&self, file: &Path) -> Result<Candidate, String> {
        self.unpack(Package::read(file)?)
    }

    pub(super) fn unpack(&self, package: Package) -> Result<Candidate, String> {
        let name = random_name().map_err(|error| error.to_string())?;
        let folder = self.folder.join(PROGRAMS).join(name);
        fs::create_dir_all(&folder)
            .map_err(|error| format!("The extension could not be saved: {error}"))?;
        // From here on the files are deleted if anything goes wrong.
        let mut candidate = Candidate {
            extension: None,
            is_signed: package.signed_id.is_some(),
            is_from_store: package.is_from_store,
            folder,
        };
        package.unpack(&candidate.folder)?;
        let extension =
            Extension::load_program(&candidate.folder, package.signed_id, &self.language)
                .map_err(|error| format!("The extension has a fault: {error}"))?;
        candidate.extension = Some(extension);
        Ok(candidate)
    }
}

impl Drop for Candidate {
    fn drop(&mut self) {
        if !self.folder.as_os_str().is_empty() {
            let _ = fs::remove_dir_all(&self.folder);
        }
    }
}

impl Extensions {
    /// Loads the extensions that the user has added, and those in the folders `copied`. One that
    /// does not work is left out.
    pub fn load_installed(&self, copied: Vec<PathBuf>) {
        let mut library = Library::open(&self.storage_folder, copied);
        self.use_waiting_updates(&mut library);
        library.clean_up(&self.storage_folder);
        if let Some(error) = &library.error {
            eprintln!("sanderling: {error}");
        }
        let is_off = |folder: &PathBuf| {
            let mut records = library.saved.extensions.values();
            records
                .any(|it| !it.is_on && matches!(&it.place, Place::Folder(path) if path == folder))
        };
        for folder in library.copied.iter().filter(|folder| !is_off(folder)) {
            let extension = Extension::load(folder, &self.language);
            if let Err(error) = extension.and_then(|extension| self.add(extension)) {
                eprintln!("sanderling: could not load {}: {error}", folder.display());
            }
        }
        for (id, record) in &library.saved.extensions {
            if record.is_program() && self.is_unfinished(id) {
                self.unfinished.borrow_mut().push(id.clone());
            } else if record.is_on
                && record.is_program()
                && let Err(error) = self.load_record(id, record).and_then(|it| self.add(it))
            {
                eprintln!("sanderling: could not load the extension {id}: {error}");
            }
        }
        *self.library.borrow_mut() = library;
    }

    pub(super) fn load_record(
        &self,
        id: &str,
        record: &Record,
    ) -> Result<Extension, Box<dyn std::error::Error>> {
        let folder = record.folder(&self.storage_folder);
        if record.is_program() {
            Extension::load_program(&folder, Some(id.to_owned()), &self.language)
        } else {
            Extension::load(&folder, &self.language)
        }
    }

    /// For [`Extensions::add_candidate`].
    pub fn opener(&self) -> Opener {
        Opener {
            folder: self.storage_folder.clone(),
            language: self.language.clone(),
        }
    }

    /// What the user should know before the extension is added. Fails if it cannot be.
    pub fn install_question(&self, candidate: &Candidate) -> Result<InstallQuestion, String> {
        let extension = candidate
            .extension
            .as_ref()
            .ok_or("There is no extension.")?;
        let name = short_name(&extension.name);
        if self.is_unfinished(&extension.id) {
            return Err(format!("{name} is still being moved here."));
        }
        let library = self.library.borrow();
        let old = library.saved.extensions.get(&extension.id);
        let is_copied = self.get(&extension.id).is_some() && old.is_none();
        if is_copied || old.is_some_and(|old| !old.is_program()) {
            return Err(format!(
                "{name} is there already, in a folder. Delete that folder first."
            ));
        }
        if old.is_some_and(Record::is_malware) {
            return Err(format!(
                "{name} is there already. {}",
                Mark::Malware.describe()
            ));
        }
        if old.is_some_and(Record::is_signed) && !candidate.is_signed {
            // It would get the data of the one that is there.
            return Err(format!(
                "{name} is there already, signed by its maker, and this file is not signed. \
                 Remove the other one first."
            ));
        }
        let wishes = permissions::wishes(&extension.all_access());
        let mut message = match wishes.as_slice() {
            [] => "It asks for no special permissions.".to_owned(),
            [wish] => format!("It can {wish}."),
            wishes => format!("It can:\n• {}", wishes.join("\n• ")),
        };
        if !extension.unsupported.is_empty() {
            let parts = extension.missing_parts();
            message += &format!("\nSanderling does not have all it needs yet: {parts}.");
        }
        if !candidate.is_signed {
            message += "\nThe file is not signed. Add it only if you trust where it is from.";
        }
        let version = short_name(&extension.version);
        Ok(InstallQuestion {
            title: match old {
                Some(_) => format!("Replace {name} with version {version}?"),
                None => format!("Add {name}?"),
            },
            message,
            icon: extension.icon.clone(),
        })
    }

    /// Adds an extension from a file, in place of an older version, and runs it.
    pub fn add_candidate(&self, mut candidate: Candidate) -> Result<(), String> {
        // It may have changed since the question.
        self.install_question(&candidate)?;
        let extension = candidate.extension.take().ok_or("There is no extension.")?;
        let id = extension.id.clone();
        let folder = candidate.folder.file_name().unwrap_or_default();
        let place = Place::Program {
            folder: folder.to_string_lossy().into_owned(),
            is_signed: candidate.is_signed,
            from: None,
            is_from_store: candidate.is_from_store,
        };
        let mut library = self.library.borrow_mut();
        let old = library.saved.extensions.get(&id).cloned();
        if library.saved.leftovers.contains(&id) {
            // It has been removed, and starts anew.
            delete(&self.storage_folder.join(&id))?;
        }
        let record = Record::new(place, true);
        library.change(&self.storage_folder, |saved| {
            saved.leftovers.remove(&id);
            saved.extensions.insert(id.clone(), record);
        })?;
        drop(library);
        // Now the files belong to the list.
        candidate.folder = PathBuf::new();

        self.unload(&id);
        let result = self.add(extension).map_err(|error| error.to_string());
        if let Some(old) = old {
            let _ = fs::remove_dir_all(old.folder(&self.storage_folder));
        }
        result
    }

    /// Whether [`Extensions::remove`] works for it.
    pub fn can_remove(&self, id: &str) -> bool {
        let library = self.library.borrow();
        let record = library.saved.extensions.get(id);
        record.is_some_and(Record::is_program)
    }

    /// Also of one that is switched off.
    pub fn name_and_icon(&self, id: &str) -> Option<(String, Option<PathBuf>)> {
        if let Some(installed) = self.get(id) {
            let extension = &installed.extension;
            return Some((short_name(&extension.name), extension.icon.clone()));
        }
        let library = self.library.borrow();
        let extension = self.load_record(id, library.saved.extensions.get(id)?);
        // One with a fault can be removed too.
        Some(match extension {
            Ok(extension) => (short_name(&extension.name), extension.icon),
            Err(_) => ("this extension".into(), None),
        })
    }

    pub fn turn_on(&self, id: &str) -> Result<(), String> {
        if self.get(id).is_some() {
            return Ok(());
        }
        let record = self.library.borrow().saved.extensions.get(id).cloned();
        let record = record.ok_or("There is no such extension.")?;
        if record.is_program() && self.is_unfinished(id) {
            return Err("It is still being moved here.".into());
        }
        if record.is_malware() {
            return Err(Mark::Malware.describe().into());
        }
        let extension = self.load_record(id, &record);
        let added = extension.and_then(|extension| self.add(extension));
        added.map_err(|error| error.to_string())?;
        self.library
            .borrow_mut()
            .change(&self.storage_folder, |saved| {
                if record.is_program() {
                    saved
                        .extensions
                        .entry(id.to_owned())
                        .and_modify(|it| it.is_on = true);
                } else {
                    saved.extensions.remove(id);
                }
            })
    }

    /// Asks the user again before the extension starts one of its programs.
    pub fn forget_programs(&self, id: &str) -> Result<(), String> {
        let installed = self.get(id).ok_or("There is no such extension.")?;
        let mut session = installed.session.borrow_mut();
        installed
            .companions
            .borrow_mut()
            .forget_decisions(&mut session)
    }

    /// Stops an extension. Its data stays.
    pub fn turn_off(&self, id: &str) -> Result<(), String> {
        let folder = self
            .get(id)
            .map(|installed| installed.extension.folder.clone());
        let mut library = self.library.borrow_mut();
        // With the name that the folder has in the list of those that were copied.
        let copied = library
            .copied
            .iter()
            .find(|copied| folder.is_some() && copied.canonicalize().ok() == folder);
        let copied = copied.cloned();
        library.change(&self.storage_folder, |saved| {
            if let Some(record) = saved.extensions.get_mut(id) {
                record.is_on = false;
            } else if let Some(copied) = copied {
                let record = Record::new(Place::Folder(copied), false);
                saved.extensions.insert(id.to_owned(), record);
            }
        })?;
        drop(library);
        self.unload(id);
        self.changes.set(self.changes.get() + 1);
        Ok(())
    }

    /// Removes an extension that was added from a file, with all its data. `forget` deletes what the
    /// engine has saved for the pages of an extension, by its id, and returns whether all is gone.
    pub fn remove(&self, id: &str, forget: &dyn Fn(&str) -> bool) -> Result<(), String> {
        let mut library = self.library.borrow_mut();
        let record = library.saved.extensions.get(id).cloned();
        let Some(record) = record.filter(Record::is_program) else {
            return Err("This extension is in a folder that you have copied. Delete that.".into());
        };
        library.change(&self.storage_folder, |saved| {
            saved.extensions.remove(id);
            saved.leftovers.insert(id.to_owned());
        })?;
        drop(library);
        self.stop_moving(id);
        self.unload(id);
        self.forget_proxy(id);
        self.changes.set(self.changes.get() + 1);
        let _ = fs::remove_dir_all(record.folder(&self.storage_folder));
        self.forget_removed(forget);
        Ok(())
    }

    /// Deletes what removed extensions have saved. Call this at the start too, for files that were
    /// still in use when they were removed. See [`Extensions::remove`] for `forget`.
    pub fn forget_removed(&self, forget: &dyn Fn(&str) -> bool) {
        let mut library = self.library.borrow_mut();
        let leftovers = library.saved.leftovers.iter();
        let gone: Vec<_> = leftovers
            .filter(|id| delete(&self.storage_folder.join(id)).is_ok() & forget(id))
            .cloned()
            .collect();
        if gone.is_empty() {
            return;
        }
        let changed = library.change(&self.storage_folder, |saved| {
            saved.leftovers.retain(|id| !gone.contains(id));
        });
        if let Err(error) = changed {
            eprintln!("sanderling: {error}");
        }
    }

    /// Has the data of an extension deleted at the next start, unless it gets a record before.
    pub(super) fn set_leftover(&self, id: &str) -> Result<(), String> {
        let mut library = self.library.borrow_mut();
        library.change(&self.storage_folder, |saved| {
            saved.leftovers.insert(id.to_owned());
        })
    }

    pub(super) fn set_record(&self, id: &str, place: Place, is_on: bool) -> Result<(), String> {
        let mut library = self.library.borrow_mut();
        library.change(&self.storage_folder, |saved| {
            saved.leftovers.remove(id);
            let record = Record::new(place, is_on);
            saved.extensions.insert(id.to_owned(), record);
        })
    }

    /// Runs one that has all its data now, unless it is switched off.
    pub(super) fn run_if_on(&self, id: &str) -> Result<(), String> {
        let record = self.library.borrow().saved.extensions.get(id).cloned();
        if let Some(record) = record.filter(|record| record.is_on) {
            let extension = self.load_record(id, &record);
            let added = extension.and_then(|extension| self.add(extension));
            added.map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    /// What those that run are called, by their ids.
    pub fn names(&self) -> HashMap<String, String> {
        let name = |it: &Rc<Installed>| (it.extension.id.clone(), short_name(&it.extension.name));
        self.all().iter().map(name).collect()
    }

    /// All extensions for the page that shows them, also those that are switched off.
    pub fn list(&self) -> Value {
        let library = self.library.borrow();
        let mut items = Vec::new();
        for installed in self.all().iter() {
            let extension = &installed.extension;
            let record = library.saved.extensions.get(&extension.id);
            let mut item = describe(extension, record, true);
            item["programs"] = installed
                .companions
                .borrow()
                .describe(record.is_some_and(Record::is_signed));
            items.push(item);
        }
        for (id, record) in &library.saved.extensions {
            if self.get(id).is_some() {
                continue;
            }
            items.push(match self.load_record(id, record) {
                Ok(extension) => describe(&Arc::new(extension), Some(record), record.is_on),
                Err(error) => faulty(id, record.is_program(), record.is_on, &error.to_string()),
            });
        }
        // Those that did not load at the start.
        let loaded: Vec<_> = self
            .all()
            .iter()
            .map(|it| it.extension.folder.clone())
            .collect();
        for folder in &library.copied {
            let is_known =
                folder
                    .canonicalize()
                    .is_ok_and(|path| loaded.contains(&path))
                    || library.saved.extensions.values().any(
                        |record| matches!(&record.place, Place::Folder(path) if path == folder),
                    );
            if !is_known {
                let error = match Extension::load(folder, &self.language) {
                    Ok(extension) => format!("{} is there twice", extension.name),
                    Err(error) => error.to_string(),
                };
                items.push(faulty("", false, true, &error));
            }
        }
        items.sort_by_cached_key(|item| item["name"].as_str().unwrap_or_default().to_lowercase());
        items.into()
    }
}

pub(super) fn delete(folder: &Path) -> Result<(), String> {
    match fs::remove_dir_all(folder) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(format!(
            "Old data of the extension could not be deleted: {error}"
        )),
        _ => Ok(()),
    }
}

/// See [`Extensions::list`].
fn describe(extension: &Arc<Extension>, record: Option<&Record>, is_on: bool) -> Value {
    let is_program = record.is_some_and(Record::is_program);
    let source = match record {
        Some(Record {
            place: Place::Program {
                from: Some(from), ..
            },
            ..
        }) => format!("Moved from {from}"),
        Some(Record {
            place:
                Place::Program {
                    is_from_store: true,
                    ..
                },
            ..
        }) => "From the Chrome Web Store".to_owned(),
        Some(record) if record.is_signed() => "From a file signed by its maker".to_owned(),
        Some(record) if record.is_program() => "From a file that is not signed".to_owned(),
        _ => format!("From the folder {}", extension.folder.display()),
    };
    let options = extension.options_page.as_ref().filter(|_| is_on);
    let wishes = permissions::wishes(&extension.all_access());
    json!({
        "id": extension.id,
        "name": extension.name,
        "version": extension.version,
        "description": extension.manifest["description"].as_str().unwrap_or_default(),
        "icon": extension.icon.as_deref().and_then(icon),
        "is_on": is_on,
        "can_remove": is_program,
        "options": options.and_then(|page| extension.url(page)).map(String::from),
        "permissions": wishes,
        "unsupported": extension.missing_parts(),
        "source": source,
        // A newer version that waits for a break, and one that waits for the user.
        "next": record.and_then(|record| Some(&record.next.as_ref()?.version)),
        "blocked": record.and_then(|record| Some(record.blocked.as_ref()?.mark.describe())),
        "is_malware": record.is_some_and(Record::is_malware),
        "declined": record.and_then(|record| record.declined.as_ref()),
        "error": null,
    })
}

fn faulty(id: &str, can_remove: bool, is_on: bool, error: &str) -> Value {
    json!({
        "id": id,
        "name": "An extension that does not load",
        "version": "",
        "description": "",
        "icon": null,
        "is_on": is_on,
        "can_remove": can_remove,
        "options": null,
        "permissions": [],
        "unsupported": "",
        "source": "",
        "error": error,
    })
}

pub(super) fn icon(path: &Path) -> Option<String> {
    let kind = mime_guess::from_path(path).first()?;
    if kind.type_() != "image" || path.metadata().ok()?.len() > LARGEST_ICON {
        return None;
    }
    let picture = BASE64_STANDARD.encode(fs::read(path).ok()?);
    Some(format!("data:{kind};base64,{picture}"))
}

/// For the browser's own questions, where a name must not look like more than that.
pub(super) fn short_name(name: &str) -> String {
    let is_shown = |c: &char| {
        // Characters that change the direction of the text, or show nothing.
        !c.is_control()
            && !matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
    };
    let name: String = name.chars().filter(is_shown).take(LONGEST_NAME).collect();
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() {
        "an extension without a name".into()
    } else {
        name
    }
}

impl Extension {
    /// What it can do without another question, with the sites that its scripts run on.
    pub(super) fn all_access(&self) -> Access {
        let mut access = self.access();
        let scripts = self.manifest["content_scripts"].as_array();
        let sites = scripts
            .into_iter()
            .flatten()
            .filter_map(|script| script["matches"].as_array())
            .flatten();
        access
            .origins
            .extend(sites.filter_map(|site| site.as_str().map(str::to_owned)));
        access
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_in_questions() {
        assert_eq!(short_name("Dark\n\n Reader\u{202e}"), "Dark Reader");
        assert_eq!(short_name("\u{200b}"), "an extension without a name");
        assert_eq!(short_name(&"a".repeat(500)).len(), LONGEST_NAME);
    }

    #[test]
    fn ids() {
        assert!(is_id("odlameecjipmbmbejkplpemijjgpljce"));
        assert!(!is_id("../ameecjipmbmbejkplpemijjgpljce"));
        assert!(!is_id("a"));
    }
}
