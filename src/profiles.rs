//! Several people, or work and home, in one browser: each profile has its own tabs, cookies,
//! bookmarks, history, extensions and settings.
//!
//! A profile is a folder with all the browser's files, and so a process of its own, see `running`.
//! The first one is the folder that the browser has always had. It stays where it is, so versions
//! that know nothing of profiles find everything in its place. The others are in it:
//!
//! - `profiles/ID/`: the files of a profile.
//! - `profiles/ID/about.json`: its name, color and picture. `profiles/main/` has only this and the next.
//! - `profiles/ID/picture.png`: its picture, if that is one of its own.
//! - `profiles/ID/figure.fig`: what that was made from, if it is a 3D avatar, see `avatars`.
//! - `profiles/last`: the ID of the one that was used last, which opens when nobody says which.
//!
//! This keeps things apart. It does not protect them from others who use the same account of the
//! computer, and nothing in the browser may say that it does.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs;
use std::hash::{BuildHasher, RandomState};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::SystemTime;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use sanderling::whole_file;
use sanderling_imagine::Figure;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use vello_cpu::Pixmap;

use crate::settings::Settings;
use crate::{browser, picture, running};

/// The option that says which profile, as in `--profile=ID`.
pub const OPTION: &str = "--profile=";
/// The same from one process of the browser to another. A version that does not know profiles
/// passes over it, and would not start with the option.
const VARIABLE: &str = "SANDERLING_PROFILE";
/// There if the browser that runs has started this one only for another profile.
const SWITCH: &str = "SANDERLING_PROFILE_SWITCH";

/// The ID of the first one.
pub const MAIN: &str = "main";
const FOLDER: &str = "profiles";
const ABOUT: &str = "about.json";
const IMAGE: &str = "picture.png";
const FIGURE: &str = "figure.fig";
const LAST: &str = "last";
/// Starts the names of folders that are being deleted. No ID has a dot.
const DELETED: &str = ".deleted-";

/// The picture that means the one in `IMAGE`, and how wide and high that is.
const OWN: &str = "own";
const IMAGE_SIZE: u32 = 256;
const LARGEST_IMAGE: usize = 512 << 10;
/// They are about 600 KB.
const LARGEST_FIGURE: u64 = 4 << 20;

const LONGEST_NAME: usize = 40;
/// More do not fit on a menu, and each has files of its own.
const MOST: usize = 30;

/// White letters can be read on all of them.
pub const COLORS: [(&str, [u8; 3]); 8] = [
    ("blue", [0x1f, 0x6f, 0xeb]),
    ("purple", [0x7b, 0x4f, 0xe0]),
    ("pink", [0xc2, 0x35, 0x7c]),
    ("red", [0xc9, 0x37, 0x37]),
    ("orange", [0xb4, 0x53, 0x09]),
    ("green", [0x2a, 0x7a, 0x3e]),
    ("teal", [0x0e, 0x74, 0x7a]),
    ("gray", [0x5b, 0x61, 0x70]),
];

/// What can be on the circle instead of the first letter: outlines on a square of 24, as in SVG.
pub const PICTURES: [(&str, &str); 10] = [
    ("person", "M12 12a4.5 4.5 0 1 0 0-9 4.5 4.5 0 0 0 0 9z M3.5 20.5c0-4.2 3.8-6.5 8.5-6.5s8.5 2.3 8.5 6.5z"),
    ("home", "M12 3 2.5 11.5h2.7v9h5v-6h3.6v6h5v-9h2.7z"),
    ("work", "M8.5 7V4.5h7V7H20a1 1 0 0 1 1 1v4.3H3V8a1 1 0 0 1 1-1z M10.2 6.1V7h3.6v-.9z M3 13.8h7v1.6h4v-1.6h7V19a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1z"),
    ("school", "M12 4 1.5 9.5 12 15l10.5-5.5z M6 13.3V17c0 1.6 2.7 3 6 3s6-1.4 6-3v-3.7l-6 3.1z"),
    ("star", "M12 2.5l2.9 6 6.6.9-4.8 4.6 1.2 6.5-5.9-3.1-5.9 3.1 1.2-6.5-4.8-4.6 6.6-.9z"),
    ("heart", "M12 20.5S3 15 3 8.8C3 6 5.1 4 7.6 4 9.5 4 11.1 5 12 6.6 12.9 5 14.5 4 16.4 4 18.9 4 21 6 21 8.800c0 6.2-9 11.7-9 11.700z"),
    ("game", "M7.5 6.500h9a5.5 5.5 0 0 1 5.4 6.500l-.6 3.400a2.7 2.7 0 0 1-4.8 1.100l-1.5-2H9l-1.5 2a2.7 2.7 0 0 1-4.8-1.100L2.1 13a5.5 5.5 0 0 1 5.4-6.500z M7.2 8.800v1.500H5.700v1.400h1.500v1.500h1.400v-1.500h1.500v-1.400H8.600V8.800z M15 11a1.3 1.3 0 1 0 2.6 0 1.3 1.3 0 1 0-2.6 0z"),
    ("leaf", "M20.5 3.500C10 3.5 4 8 4 14.500c0 1.5.4 2.8 1 3.800l-2 2 1.2 1.2 2.2-2.100c1 .6 2.3 1 3.8 1C17 20.4 20.5 14 20.5 3.500z"),
    ("music", "M9 4.500l11-2V16a3 3 0 1 1-2-2.800V7.500l-7 1.300V18a3 3 0 1 1-2-2.800z"),
    ("moon", "M20 14.500A8.5 8.5 0 1 1 9.5 4 7 7 0 0 0 20 14.500z"),
];

/// How a profile looks. Names of colors and pictures that this version does not know stay.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct About {
    pub name: String,
    pub color: String,
    /// Empty is the first letter of the name, and `OWN` is one of its own.
    pub picture: String,
    #[serde(skip)]
    own: Option<Rc<Own>>,
    /// What newer versions have put there.
    #[serde(flatten)]
    rest: Map<String, Value>,
}

/// A picture that is not one of `PICTURES`.
#[derive(Debug)]
struct Own {
    /// When its file was written.
    at: Option<SystemTime>,
    png: Vec<u8>,
    /// As it was shown so far, by its width.
    shown: RefCell<HashMap<u32, Option<Arc<Pixmap>>>>,
}

impl PartialEq for Own {
    fn eq(&self, other: &Self) -> bool {
        self.at == other.at && self.png == other.png
    }
}

/// What the user has typed and chosen for a profile.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Look {
    pub name: String,
    pub color: String,
    pub picture: String,
    /// A new picture of its own, as PNG in base64. None keeps the one that is there.
    pub image: Option<String>,
    /// The number of the avatar that the new picture shows, and the avatar's file.
    pub avatar: Option<String>,
    #[serde(skip)]
    pub figure: Option<Vec<u8>>,
}

impl About {
    /// What nobody has given a name or a color yet. The first profile is blue.
    fn or_usual(mut self, id: &str) -> Self {
        if self.name.trim().is_empty() {
            self.name = if id == MAIN { "Main" } else { "Profile" }.into();
        }
        if self.color.is_empty() {
            self.color = COLORS[0].0.into();
        }
        self
    }

    pub fn rgb(&self) -> [u8; 3] {
        let known = COLORS.iter().find(|(name, _)| *name == self.color);
        known.unwrap_or(&COLORS[0]).1
    }

    /// As in SVG. None is the letter.
    pub fn outline(&self) -> Option<&'static str> {
        let known = PICTURES.iter().find(|(name, _)| *name == self.picture);
        known.map(|(_, outline)| *outline)
    }

    /// The profile's own picture, this wide and high. None if it has none.
    pub fn image(&self, size: u32) -> Option<Arc<Pixmap>> {
        let own = self.own.as_ref()?;
        let mut shown = own.shown.borrow_mut();
        let make = || picture::from_bytes(&own.png, size).map(Arc::new);
        shown.entry(size).or_insert_with(make).clone()
    }

    pub fn letter(&self) -> String {
        let first = self.name.trim().chars().next();
        first.map_or("?".into(), |first| first.to_uppercase().collect())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    pub id: String,
    pub about: About,
}

/// The profile of this process.
static CURRENT: OnceLock<String> = OnceLock::new();

/// Whether `id` can be one. They become the names of folders.
fn is_id(id: &str) -> bool {
    let is_letter = |letter: u8| letter.is_ascii_lowercase() || letter.is_ascii_digit();
    !id.is_empty() && id.len() <= 32 && id.bytes().all(is_letter)
}

/// Says which profile this process is for. Call this before anything asks for its folder, and
/// before there are other threads. `wanted` is from the command line, and `is_usual` says whether
/// the browser starts with the one that was used last otherwise, and not with the first one.
///
/// Returns whether another profile's window has asked for it.
pub fn begin(wanted: Option<&str>, is_usual: bool) -> Result<bool, String> {
    let told = std::env::var(VARIABLE).ok();
    let is_switch = std::env::var_os(SWITCH).is_some();
    // Programs that are started from here may open links again some time.
    // SAFETY: there are no other threads yet.
    unsafe {
        std::env::remove_var(VARIABLE);
        std::env::remove_var(SWITCH);
    }
    let Ok(root) = browser::shared_folder() else {
        // Whoever needs it says so.
        return Ok(false);
    };
    let _ = CURRENT.set(chosen(&root, wanted.or(told.as_deref()), is_usual)?);
    Ok(is_switch)
}

fn chosen(root: &Path, wanted: Option<&str>, is_usual: bool) -> Result<String, String> {
    match wanted {
        Some(id) if !exists(root, id) => Err(format!("there is no profile {id}")),
        Some(id) => Ok(id.to_owned()),
        None if is_usual => Ok(last(root)),
        // Programs that drive the browser must not get whatever the user looked at last.
        None => Ok(MAIN.into()),
    }
}

/// The ID of this process' profile.
pub fn current() -> &'static str {
    CURRENT.get().map_or(MAIN, String::as_str)
}

/// The folder of this process' profile, given that of the browser.
pub fn current_folder(root: PathBuf) -> PathBuf {
    folder(&root, current())
}

/// Where the files of a profile are.
fn folder(root: &Path, id: &str) -> PathBuf {
    match id {
        MAIN => root.to_owned(),
        _ => root.join(FOLDER).join(id),
    }
}

fn about_file(root: &Path, id: &str) -> PathBuf {
    root.join(FOLDER).join(id).join(ABOUT)
}

fn exists(root: &Path, id: &str) -> bool {
    id == MAIN || is_id(id) && about_file(root, id).is_file()
}

/// The one that was used last.
fn last(root: &Path) -> String {
    let last = fs::read_to_string(root.join(FOLDER).join(LAST)).unwrap_or_default();
    match last.trim() {
        id if exists(root, id) => id.into(),
        _ => MAIN.into(),
    }
}

/// Notes that somebody uses this one now. Does nothing as long as there is only one.
pub fn note_use() {
    let Ok(root) = browser::shared_folder() else {
        return;
    };
    if root.join(FOLDER).is_dir() && last(&root) != current() {
        // Only the next start would know.
        let _ = whole_file::write(&root.join(FOLDER).join(LAST), current().as_bytes());
    }
}

/// All of them: the first one, then the others by name.
pub fn all() -> Vec<Profile> {
    browser::shared_folder().map_or_else(|_| all_in(Path::new("")), |root| all_in(&root))
}

fn all_in(root: &Path) -> Vec<Profile> {
    let read = |id: &str| {
        let text = whole_file::read(&about_file(root, id)).unwrap_or_default();
        let mut about: About = serde_json::from_slice(&text).unwrap_or_default();
        if about.picture == OWN {
            about.own = own_picture(&root.join(FOLDER).join(id).join(IMAGE));
        }
        Profile {
            id: id.into(),
            about: about.or_usual(id),
        }
    };
    let folders = fs::read_dir(root.join(FOLDER)).into_iter().flatten().flatten();
    let ids = folders.filter_map(|folder| folder.file_name().into_string().ok());
    let mut others: Vec<_> = ids
        .filter(|id| id != MAIN && exists(root, id))
        .map(|id| read(&id))
        .collect();
    others.sort_by_cached_key(|profile| (profile.about.name.to_lowercase(), profile.id.clone()));
    others.insert(0, read(MAIN));
    others
}

/// Reads the file only if it is not the one from before.
fn own_picture(path: &Path) -> Option<Rc<Own>> {
    thread_local! {
        static READ: RefCell<HashMap<PathBuf, Rc<Own>>> = RefCell::default();
    }
    let file = path.metadata().ok().filter(|file| file.len() <= LARGEST_IMAGE as u64)?;
    let at = file.modified().ok();
    READ.with_borrow_mut(|read| {
        if let Some(own) = read.get(path).filter(|own| own.at == at) {
            return Some(own.clone());
        }
        let png = fs::read(path).ok().filter(|png| picture::is_png(png, IMAGE_SIZE))?;
        let own = Rc::new(Own {
            at,
            png,
            shown: RefCell::default(),
        });
        read.insert(path.to_owned(), own.clone());
        Some(own)
    })
}

/// Some letters turn the direction of the text after them, as in the title of a window.
fn is_plain(letter: &char) -> bool {
    !letter.is_control() && !matches!(letter, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Checks what the user has typed and chosen. Returns the name and the new picture of its own.
fn checked(look: &Look) -> Result<(String, Option<Vec<u8>>), String> {
    let Look { name, color, picture, image, .. } = look;
    let name: String = name.split_whitespace().collect::<Vec<_>>().join(" ");
    let name: String = name.chars().filter(is_plain).take(LONGEST_NAME).collect();
    if name.is_empty() {
        return Err("Give the profile a name.".into());
    }
    let is_color = COLORS.iter().any(|(known, _)| *known == color);
    let is_picture = picture.is_empty() || picture == OWN || PICTURES.iter().any(|(known, _)| *known == picture);
    if !is_color || !is_picture {
        return Err("There is no such color or picture.".into());
    }
    // One that was chosen and then left for another is not kept.
    let image = image.as_ref().filter(|_| picture == OWN);
    let image = image.map(|text| {
        let png = (text.len() <= LARGEST_IMAGE / 3 * 4).then(|| BASE64_STANDARD.decode(text).ok());
        let png = png.flatten().filter(|png| picture::is_png(png, IMAGE_SIZE));
        png.ok_or_else(|| "This picture cannot be used.".to_owned())
    });
    Ok((name, image.transpose()?))
}

/// The file with its looks is written last, because a folder is a profile from then on.
fn save(
    root: &Path,
    id: &str,
    about: &About,
    image: Option<Vec<u8>>,
    figure: Option<&[u8]>,
) -> Result<(), String> {
    let text = serde_json::to_vec_pretty(about).map_err(|error| error.to_string())?;
    let path = root.join(FOLDER).join(id).join(IMAGE);
    let figure_path = path.with_file_name(FIGURE);
    // It belongs to the picture from before.
    let is_old = image.is_some() || about.picture != OWN;
    let removed = match figure_path.exists() && is_old {
        true => fs::remove_file(&figure_path),
        false => Ok(()),
    };
    removed
        .and_then(|()| image.map_or(Ok(()), |png| whole_file::write(&path, &png)))
        .and_then(|()| match figure.filter(|_| about.picture == OWN) {
            Some(figure) => whole_file::write(&figure_path, figure),
            None => Ok(()),
        })
        .and_then(|()| whole_file::write(&about_file(root, id), &text))
        .map_err(|error| format!("The profile could not be saved: {error}"))
}

/// Makes a new one, which starts with what is set in this one, except what says something about
/// sites. Returns its ID.
pub fn add(look: &Look, settings: &Settings) -> Result<String, String> {
    let root = browser::shared_folder().map_err(|error| error.to_string())?;
    add_in(&root, look, settings)
}

fn add_in(root: &Path, look: &Look, settings: &Settings) -> Result<String, String> {
    let (name, image) = checked(look)?;
    if all_in(root).len() >= MOST {
        return Err(format!("There is room for {MOST} profiles."));
    }
    let id = format!("{:016x}", RandomState::new().hash_one(std::process::id()));
    let folder = folder(root, &id);
    let about = About {
        name,
        color: look.color.clone(),
        picture: look.picture.clone(),
        ..About::default()
    };
    running::create_folder(&folder)
        .and_then(|()| settings.for_new_profile().save(&folder))
        .map_err(|error| format!("The profile could not be made: {error}"))?;
    save(root, &id, &about, image, look.figure.as_deref())?;
    Ok(id)
}

/// The 3D avatar that the picture of a profile shows, if it is one. Takes some milliseconds.
pub fn figure(id: &str) -> Option<Figure> {
    figure_in(&browser::shared_folder().ok()?, id)
}

/// Whether the picture of a profile shows a 3D avatar, without reading that.
pub fn has_figure(profile: &Profile) -> bool {
    let file = |root: PathBuf| root.join(FOLDER).join(&profile.id).join(FIGURE);
    profile.about.own.is_some() && browser::shared_folder().is_ok_and(|root| file(root).is_file())
}

fn figure_in(root: &Path, id: &str) -> Option<Figure> {
    let path = root.join(FOLDER).join(id).join(FIGURE);
    path.metadata().ok().filter(|file| file.len() <= LARGEST_FIGURE)?;
    Figure::read(&fs::read(path).ok()?)
}

pub fn change(id: &str, look: &Look) -> Result<(), String> {
    let root = browser::shared_folder().map_err(|error| error.to_string())?;
    change_in(&root, id, look)
}

fn change_in(root: &Path, id: &str, look: &Look) -> Result<(), String> {
    let (name, image) = checked(look)?;
    let profile = all_in(root).into_iter().find(|profile| profile.id == id);
    let mut about = profile.ok_or("There is no such profile any more.")?.about;
    about.name = name;
    (about.color, about.picture) = (look.color.clone(), look.picture.clone());
    save(root, id, &about, image, look.figure.as_deref())
}

/// Deletes one with all that is in it. Not the first, as the others are in its folder, nor one that
/// is open.
pub fn remove(id: &str) -> Result<(), String> {
    let root = browser::shared_folder().map_err(|error| error.to_string())?;
    if id == current() {
        return Err("This profile is open. Delete it from another one.".into());
    }
    remove_in(&root, id)
}

fn remove_in(root: &Path, id: &str) -> Result<(), String> {
    if id == MAIN {
        return Err("The first profile cannot be deleted.".into());
    }
    if !exists(root, id) {
        return Err("There is no such profile any more.".into());
    }
    let folder = folder(root, id);
    let failed = |error: io::Error| format!("The profile could not be deleted: {error}");
    if running::is_running(&folder).map_err(failed)? {
        return Err("This profile is open. Close its windows first.".into());
    }
    // In one step, so that there never is half a profile.
    let aside = root.join(FOLDER).join(format!("{DELETED}{id}"));
    fs::rename(&folder, &aside).map_err(failed)?;
    fs::remove_dir_all(aside).map_err(|error| {
        format!("Some files of the profile are still there and go at the next start: {error}")
    })
}

/// Deletes what is left of profiles that were not deleted whole.
pub fn clean_up() {
    let Ok(root) = browser::shared_folder() else {
        return;
    };
    for entry in fs::read_dir(root.join(FOLDER)).into_iter().flatten().flatten() {
        if entry.file_name().to_string_lossy().starts_with(DELETED) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// Opens another one: brings its window to the front, or starts it.
pub fn open(id: &str) -> Result<(), String> {
    let root = browser::shared_folder().map_err(|error| error.to_string())?;
    if !exists(&root, id) {
        return Err("There is no such profile any more.".into());
    }
    let id = id.to_owned();
    // The other one can take a moment to answer.
    let opening = thread::Builder::new().name("Profile".into()).spawn(move || {
        if running::bring_to_front(&folder(&root, &id)) {
            return;
        }
        if let Err(error) = start(&id) {
            eprintln!("sanderling: could not open the profile: {error}");
        }
    });
    opening.map(drop).map_err(|error| error.to_string())
}

fn start(id: &str) -> io::Result<()> {
    let mut command = Command::new(std::env::current_exe()?);
    let mut process = on(&mut command, id)
        .env(SWITCH, "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()?;
    #[cfg(windows)]
    crate::private::let_come_to_front(process.id());
    // Otherwise it would stay in the list of processes after its end.
    let _ = process.wait();
    Ok(())
}

/// Has a process of the browser use a profile.
fn on<'a>(command: &'a mut Command, id: impl AsRef<OsStr>) -> &'a mut Command {
    command.env(VARIABLE, id)
}

/// Has a process of the browser use the same profile as this one.
pub fn on_current(command: &mut Command) -> &mut Command {
    on(command, current())
}

/// Whether it keeps passkeys on this computer, which nobody can bring back.
fn has_passkeys(id: &str) -> bool {
    let root = browser::shared_folder();
    root.is_ok_and(|root| folder(&root, id).join("profile/passkeys.json").exists())
}

/// For the page with the settings.
pub fn state() -> Value {
    let profiles = all().into_iter().map(|Profile { id, about }| {
        json!({
            "is_current": id == current(),
            "is_first": id == MAIN,
            "id": id,
            "name": about.name,
            "color": about.color,
            "picture": about.picture,
            "has_passkeys": has_passkeys(&id),
            "image": about.own.as_ref().map(|own| BASE64_STANDARD.encode(&own.png)),
        })
    });
    let colors = COLORS.map(|(name, [red, green, blue])| {
        json!({ "name": name, "value": format!("#{red:02x}{green:02x}{blue:02x}") })
    });
    let pictures = PICTURES.map(|(name, outline)| json!({ "name": name, "outline": outline }));
    json!({
        "all": profiles.collect::<Vec<_>>(),
        "colors": colors,
        "pictures": pictures,
    })
}

#[cfg(test)]
mod tests {
    use vello_cpu::kurbo::{BezPath, Shape};

    use super::*;

    fn root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("sanderling-profiles-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn look(name: &str, color: &str, picture: &str) -> Look {
        Look {
            name: name.into(),
            color: color.into(),
            picture: picture.into(),
            ..Look::default()
        }
    }

    fn png(size: u32) -> String {
        let mut png = std::io::Cursor::new(Vec::new());
        let image = image::RgbaImage::from_pixel(size, size, image::Rgba([1, 2, 3, 255]));
        image.write_to(&mut png, image::ImageFormat::Png).unwrap();
        BASE64_STANDARD.encode(png.into_inner())
    }

    #[test]
    fn names_keep_their_direction() {
        let name = |name| checked(&look(name, "red", "")).map(|(name, _)| name);
        assert_eq!(name("\u{202e}Wo\u{2066}rk\u{7}").unwrap(), "Work");
        assert!(name(" \u{202e}").is_err());
    }

    #[test]
    fn pictures_of_their_own() {
        let root = root("own");
        let with = |image: String| Look {
            image: Some(image),
            ..look("A", "red", OWN)
        };
        let id = add_in(&root, &with(png(IMAGE_SIZE)), &Settings::default()).unwrap();
        let about = all_in(&root).remove(1).about;
        assert_eq!(about.image(22).unwrap().width(), 22);
        assert_eq!(about, all_in(&root).remove(1).about);
        // So does the figure that it shows.
        let figure = || root.join(FOLDER).join(&id).join(FIGURE).exists();
        let avatar = Look { figure: Some(vec![1]), ..with(png(IMAGE_SIZE)) };
        change_in(&root, &id, &avatar).unwrap();
        assert!(figure() && figure_in(&root, &id).is_none());
        // Without a new one, the old one stays.
        change_in(&root, &id, &look("B", "red", OWN)).unwrap();
        assert!(figure());
        change_in(&root, &id, &with(png(IMAGE_SIZE))).unwrap();
        assert!(!figure());
        assert!(all_in(&root).remove(1).about.image(22).is_some());
        for wrong in [png(IMAGE_SIZE - 1), "AAAA".into(), "%".into(), "A".repeat(LARGEST_IMAGE * 2)] {
            assert!(change_in(&root, &id, &with(wrong)).is_err());
        }
        // The letter shows if the file has gone.
        fs::remove_file(root.join(FOLDER).join(&id).join(IMAGE)).unwrap();
        assert!(all_in(&root).remove(1).about.image(22).is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_first_one_stays_where_it_is() {
        let root = root("first");
        assert_eq!(folder(&root, MAIN), root);
        let all = all_in(&root);
        assert_eq!(all.len(), 1);
        assert_eq!((&*all[0].id, &*all[0].about.name), (MAIN, "Main"));
        // Looking makes nothing.
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);

        change_in(&root, MAIN, &look("  Robin  at home ", "green", "home")).unwrap();
        let about = all_in(&root).remove(0).about;
        assert_eq!((&*about.name, &*about.picture), ("Robin at home", "home"));
        assert!(remove_in(&root, MAIN).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn come_and_go() {
        let root = root("come");
        let settings = Settings {
            usage_report: Some(false),
            zoom: Some(1.5),
            camera_allowed_on: vec!["a.test".into()],
            ..Settings::default()
        };
        let work = add_in(&root, &look("Work", "teal", "work"), &settings).unwrap();
        let home = add_in(&root, &look("art", "pink", ""), &settings).unwrap();
        let names: Vec<_> = all_in(&root).into_iter().map(|profile| profile.about.name).collect();
        assert_eq!(names, ["Main", "art", "Work"]);
        let given = Settings::load(&folder(&root, &work)).unwrap();
        assert_eq!((given.usage_report, given.zoom), (Some(false), Some(1.5)));
        assert!(given.camera_allowed_on.is_empty());

        fs::write(root.join(FOLDER).join(LAST), &work).unwrap();
        assert_eq!(last(&root), work);
        assert_eq!(chosen(&root, None, true).unwrap(), work);
        assert_eq!(chosen(&root, None, false).unwrap(), MAIN);
        assert_eq!(chosen(&root, Some(&home), true).unwrap(), home);
        assert!(chosen(&root, Some("../x"), true).is_err());
        let only = running::become_only(&folder(&root, &work), None).unwrap().unwrap();
        assert!(remove_in(&root, &work).is_err());
        drop(only);
        fs::write(folder(&root, MAIN).join("history.redb"), "kept").unwrap();
        remove_in(&root, &work).unwrap();
        assert!(!folder(&root, &work).exists());
        assert!(root.join("history.redb").exists() && exists(&root, &home));
        assert!(remove_in(&root, &work).is_err());
        assert_eq!(last(&root), MAIN);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn what_newer_versions_wrote_stays() {
        let root = root("newer");
        let id = add_in(&root, &look("A", "red", "star"), &Settings::default()).unwrap();
        let text = r#"{"name": "A", "color": "gold", "picture": "castle", "guard": {"by": "main"}}"#;
        fs::write(about_file(&root, &id), text).unwrap();
        let about = all_in(&root).remove(1).about;
        assert_eq!((about.rgb(), about.outline()), (COLORS[0].1, None));
        change_in(&root, &id, &look("B", "red", "star")).unwrap();
        let about = all_in(&root).remove(1).about;
        assert_eq!((&*about.name, &about.rest["guard"]["by"]), ("B", &json!("main")));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_names_of_folders() {
        for id in ["", "..", "a/b", "a\\b", "C:", ".deleted-a", "A", "a b", &"a".repeat(33)] {
            assert!(!is_id(id), "{id}");
        }
        assert!(is_id("0123456789abcdef"));
        let root = root("names");
        for id in ["..", "0123", "../profiles"] {
            assert!(!exists(&root, id) && remove_in(&root, id).is_err());
        }
        assert!(add_in(&root, &look(" \n ", "red", ""), &Settings::default()).is_err());
        assert!(add_in(&root, &look("A", "no color", ""), &Settings::default()).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn looks() {
        for (name, outline) in PICTURES {
            let area = BezPath::from_svg(outline).expect(name).bounding_box();
            assert!(area.x0 >= 1.0 && area.y0 >= 1.0 && area.x1 <= 23.0 && area.y1 <= 23.0, "{name}: {area:?}");
        }
        let light = |part: u8| {
            let part = f32::from(part) / 255.0;
            if part <= 0.04045 { part / 12.92 } else { ((part + 0.055) / 1.055).powf(2.4) }
        };
        for (name, [red, green, blue]) in COLORS {
            let light = 0.2126 * light(red) + 0.7152 * light(green) + 0.0722 * light(blue);
            assert!(1.05 / (light + 0.05) >= 4.5, "{name}");
        }
        let about = About { name: "élan".into(), ..About::default() };
        assert_eq!(about.letter(), "É");
    }
}
