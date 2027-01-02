//! What the user has chosen, kept from one start to the next.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sanderling::spelling::Language;
use sanderling::whole_file;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use url::Url;

use crate::appearance::Appearance;
use crate::permissions::{Kind, Stored};
use crate::printing::Paper;

pub const FILE: &str = "settings.json";
/// A copy of one that could not be read.
const DAMAGED: &str = "settings.damaged.json";
const SLEEP_AFTER_MINUTES: f32 = 10.0;

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Settings {
    /// The address of a search, with `address::WORDS` for the words. None is Brave Search.
    pub search: Option<String>,
    /// What opens when the browser starts. None of them is an empty tab.
    pub start_pages: Vec<Url>,
    /// Whether the tabs that were open when the browser closed open again when it starts.
    pub reopen_tabs: bool,
    /// Whether none of these loads before it is chosen, not even the one that was in front. The
    /// browser then starts with an empty tab beside them.
    pub start_asleep: bool,
    /// Whether the browser is light or dark. None is as the system is.
    pub appearance: Option<Appearance>,
    /// Whether the window has the system's title bar, and not our own with the tabs in it. On
    /// Linux it counts at once, elsewhere from the next start.
    pub system_frame: bool,
    /// How large the window was when the browser closed: the width and the height, without the
    /// scale of the screen. If it was maximized, the size that it goes back to. None is the usual
    /// size.
    pub window_size: Option<(f64, f64)>,
    /// Whether the window was maximized then.
    pub is_maximized: bool,
    /// Whether the tabs are in a list at the side, and not in a row at the top.
    pub vertical_tabs: bool,
    /// Whether that list shows only the icons.
    pub narrow_tabs: bool,
    /// How wide it is otherwise.
    pub tabs_width: Option<f64>,
    /// Whether a small figure lives at the bottom of the window, see `companion.rs`.
    pub companion: bool,
    /// How wide the side panel of extensions is.
    pub panel_width: Option<f64>,
    /// How wide the developer tools (F12) are.
    pub devtools_width: Option<f64>,
    /// None is the system's folder for downloads.
    pub downloads: Option<PathBuf>,
    /// Whether spelling is checked and in which language.
    pub spelling: Option<Spelling>,
    /// Who reads aloud, as `sanderling_voice::voices` names them. None is the first of them.
    pub reading_voice: Option<String>,
    /// How fast text is read aloud, where 1 is normal.
    pub reading_speed: Option<f32>,
    /// How large pages are, where 1 is normal.
    pub zoom: Option<f32>,
    /// How large the browser's own text, buttons and menus are, where 1 is normal.
    pub interface_size: Option<f64>,
    /// How long a tab that is not looked at stays in memory. None is 10 minutes, and 0 for ever.
    pub sleep_after_minutes: Option<f32>,
    /// Whether ads and trackers are blocked. None is yes.
    pub ad_blocking: Option<bool>,
    /// The sites that may show ads anyway, such as `example.com`.
    pub ads_allowed_on: Vec<String>,
    /// Whether windows that pages open without a click are blocked. None is yes.
    pub pop_up_blocking: Option<bool>,
    /// Whether sites are told not to sell or share the user's data, with Global Privacy Control.
    /// None is yes.
    pub privacy_control: Option<bool>,
    /// The sites that may open them anyway, such as `example.com`.
    pub pop_ups_allowed_on: Vec<String>,
    /// The sites that may reach this computer and the network around it, such as `example.com`.
    /// Other sites on the internet cannot.
    pub local_network_allowed_on: Vec<String>,
    /// Sites that may use the camera without a question, as `capture::site` calls them.
    pub camera_allowed_on: Vec<String>,
    /// The same for the microphone, and then for the others of `permissions::Kind`.
    pub microphone_allowed_on: Vec<String>,
    pub location_allowed_on: Vec<String>,
    pub notifications_allowed_on: Vec<String>,
    /// Sites that may not, and do not get to ask either.
    pub camera_blocked_on: Vec<String>,
    pub microphone_blocked_on: Vec<String>,
    pub location_blocked_on: Vec<String>,
    pub notifications_blocked_on: Vec<String>,
    /// Whether sites that are on neither list may ask where the user is. None is yes.
    pub location_questions: Option<bool>,
    /// The same for notifications.
    pub notification_questions: Option<bool>,
    /// Whether the proxy counts that is set for the whole computer. None is yes. One that an
    /// extension has set counts in any case.
    pub system_proxy: Option<bool>,
    /// Whether pages can use WebGL. None is yes. For drivers that it does not work with.
    pub webgl: Option<bool>,
    /// Whether pages can use WebGPU, which is new here and not reviewed yet. For developers: only
    /// this file has it.
    pub webgpu: bool,
    /// Whether the graphics card decodes videos if it can. None is yes. For drivers that make
    /// mistakes.
    pub hardware_decoding: Option<bool>,
    /// Whether code can be pasted into the console (F12). The user has to allow it once.
    pub console_pasting: bool,
    /// Whether pages run in a sandbox. None is yes. For computers where it does not
    /// work: without it, a page that takes over the engine can reach everything the user can.
    pub sandbox: Option<bool>,
    /// Whether the page behind a link may be fetched before it is clicked, when the mouse is over it
    /// for a while. None is yes.
    pub guess_links: Option<bool>,
    /// Whether an empty tab asks how the user is. None is yes. What they say is never kept.
    pub mood: Option<bool>,
    /// What an empty tab calls the user. Only they give it, and no page sees it.
    pub name: Option<String>,
    /// The day on which they did not want to be asked, by its number.
    pub mood_asked_on: Option<i32>,
    /// Whether Gmail is loaded before the user opens it, see `ahead.rs`. It takes much memory.
    pub gmail_ahead: bool,
    /// Whether the page behind a link is loaded whole when the mouse is about to click the link. An
    /// experiment, see `next_page`.
    pub prepare_pages: bool,
    /// Whether a site gets the machine code of its scripts that an earlier visit made, while the
    /// browser runs. None is yes. For the day when that code turns out to be wrong.
    pub machine_code: Option<bool>,
    /// Whether that code is also there after the browser was closed. None is yes. See
    /// docs/persistent-machine-code.md.
    pub machine_code_on_disk: Option<OnDisk>,
    /// How many MiB it may take there. None is 128.
    pub machine_code_megabytes: Option<u64>,
    /// Whether the pages that the user goes to are kept. None is yes.
    pub keep_history: Option<bool>,
    /// Whether new versions are looked for and installed. None is yes.
    pub updates: Option<bool>,
    /// Whether a page opens after an update that says what is new. None is yes.
    pub whats_new: Option<bool>,
    /// The same as `updates` for extensions.
    pub extension_updates: Option<bool>,
    /// Whether the browser reports once a day that it was used, see `usage.rs`. None is yes.
    pub usage_report: Option<bool>,
    /// Whether Ctrl+Tab goes through the tabs as they stand, and not to the last used one.
    pub tabs_in_order: bool,
    /// Where pages were printed last. An empty name is a PDF file.
    pub printer: Option<String>,
    /// None is the usual one of the country.
    pub paper: Option<Paper>,
    /// Whether the backgrounds of pages are printed.
    pub print_backgrounds: bool,
}

/// None in the settings is the language of the system, if there is a dictionary for it.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Spelling {
    In(Language),
    Off(Off),
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Off {
    Off,
}

/// Which machine code is kept on the disk.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum OnDisk {
    /// All that is made of scripts that are loaded again. What was used last stays.
    All,
    /// What saves enough for its room.
    Choosy,
    Nothing,
}

impl Settings {
    /// Returns None when there are none yet, as on the first start.
    pub fn load(folder: &Path) -> Option<Self> {
        let path = folder.join(FILE);
        let result = match whole_file::read(&path) {
            Err(error) if error.kind() == ErrorKind::NotFound => return None,
            Err(error) => Err(error),
            Ok(text) => Self::read(&text).map_err(|error| {
                // The next change writes over it, and something in it may be of use to someone.
                let _ = std::fs::copy(&path, folder.join(DAMAGED));
                error.into()
            }),
        };
        // A damaged file must not keep the browser from starting.
        Some(result.unwrap_or_else(|error| {
            eprintln!("sanderling: could not read the settings: {error}");
            Self::default()
        }))
    }

    /// Leaves out only the settings that it does not understand. After an update that did not
    /// start, an older version reads what the newer one wrote.
    fn read(text: &[u8]) -> serde_json::Result<Self> {
        let all: Map<String, Value> = serde_json::from_slice(text)?;
        let is_understood = |(name, value): &(String, Value)| {
            let alone = Map::from_iter([(name.clone(), value.clone())]);
            serde_json::from_value::<Self>(alone.into()).is_ok()
        };
        let known: Map<_, _> = all.into_iter().filter(is_understood).collect();
        serde_json::from_value(known.into())
    }

    /// The dictionary for what the user writes.
    pub fn spelling_language(&self) -> Option<Language> {
        match self.spelling {
            Some(Spelling::In(language)) => Some(language),
            Some(Spelling::Off(_)) => None,
            None => Language::of_system(&sys_locale::get_locale()?),
        }
    }

    /// The sites that always may do something, or never.
    fn sites(&mut self, kind: Kind, is_allowed: bool) -> &mut Vec<String> {
        match (kind, is_allowed) {
            (Kind::Camera, true) => &mut self.camera_allowed_on,
            (Kind::Camera, false) => &mut self.camera_blocked_on,
            (Kind::Microphone, true) => &mut self.microphone_allowed_on,
            (Kind::Microphone, false) => &mut self.microphone_blocked_on,
            (Kind::Location, true) => &mut self.location_allowed_on,
            (Kind::Location, false) => &mut self.location_blocked_on,
            (Kind::Notifications, true) => &mut self.notifications_allowed_on,
            (Kind::Notifications, false) => &mut self.notifications_blocked_on,
        }
    }

    /// Keeps what a site may do. None is that it has to ask.
    pub fn set_permission(&mut self, site: &str, kind: Kind, choice: Option<bool>) {
        for is_allowed in [true, false] {
            let sites = self.sites(kind, is_allowed);
            sites.retain(|other| other != site);
            if choice == Some(is_allowed) {
                sites.push(site.to_owned());
            }
        }
    }

    /// The same in the form that is quick to look into.
    pub fn permissions(&self) -> Stored {
        let mut stored = Stored::default();
        for (kind, allowed, blocked) in [
            (Kind::Camera, &self.camera_allowed_on, &self.camera_blocked_on),
            (Kind::Microphone, &self.microphone_allowed_on, &self.microphone_blocked_on),
            (Kind::Location, &self.location_allowed_on, &self.location_blocked_on),
            (Kind::Notifications, &self.notifications_allowed_on, &self.notifications_blocked_on),
        ] {
            stored.add(allowed, kind, true);
            stored.add(blocked, kind, false);
        }
        for (kind, questions) in [
            (Kind::Location, self.location_questions),
            (Kind::Notifications, self.notification_questions),
        ] {
            if questions == Some(false) {
                stored.silence(kind);
            }
        }
        stored
    }

    /// What a new profile starts with: how the browser looks and works, and what the user has turned
    /// off for the sake of privacy. Nothing that says which sites the user knows.
    pub fn for_new_profile(&self) -> Self {
        Self {
            search: self.search.clone(),
            appearance: self.appearance,
            system_frame: self.system_frame,
            vertical_tabs: self.vertical_tabs,
            narrow_tabs: self.narrow_tabs,
            tabs_width: self.tabs_width,
            spelling: self.spelling,
            zoom: self.zoom,
            interface_size: self.interface_size,
            sleep_after_minutes: self.sleep_after_minutes,
            ad_blocking: self.ad_blocking,
            pop_up_blocking: self.pop_up_blocking,
            privacy_control: self.privacy_control,
            location_questions: self.location_questions,
            notification_questions: self.notification_questions,
            system_proxy: self.system_proxy,
            webgl: self.webgl,
            hardware_decoding: self.hardware_decoding,
            sandbox: self.sandbox,
            guess_links: self.guess_links,
            machine_code: self.machine_code,
            machine_code_on_disk: self.machine_code_on_disk,
            machine_code_megabytes: self.machine_code_megabytes,
            keep_history: self.keep_history,
            updates: self.updates,
            whats_new: self.whats_new,
            extension_updates: self.extension_updates,
            usage_report: self.usage_report,
            tabs_in_order: self.tabs_in_order,
            printer: self.printer.clone(),
            paper: self.paper,
            print_backgrounds: self.print_backgrounds,
            ..Self::default()
        }
    }

    pub fn interface_size(&self) -> f64 {
        self.interface_size.unwrap_or(1.0).clamp(0.5, 3.0)
    }

    /// How long a tab that is not looked at stays in memory. None is for ever.
    pub fn sleep_after(&self) -> Option<Duration> {
        let minutes = self.sleep_after_minutes.unwrap_or(SLEEP_AFTER_MINUTES);
        let limit = Duration::try_from_secs_f32(minutes * 60.0).ok();
        limit.filter(|limit| !limit.is_zero())
    }

    /// Keeps how large the window is, when the browser closes. Everything else stays as it is in the
    /// file: the user can have changed it by hand, and a newer version can have put something there
    /// that this one does not know. A file that cannot be read is left alone.
    pub fn save_window(
        folder: &Path,
        size: Option<(f64, f64)>,
        is_maximized: bool,
    ) -> std::io::Result<()> {
        let path = folder.join(FILE);
        let before = match whole_file::read(&path) {
            // Without a file, the next start is still the first one, see `Browser::open`.
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            result => result?,
        };
        let before: Map<String, Value> = serde_json::from_slice(&before)?;
        let mut all = before.clone();
        if let Some(size) = size {
            all.insert("window_size".into(), serde_json::to_value(size)?);
        }
        all.insert("is_maximized".into(), is_maximized.into());
        if all == before {
            return Ok(());
        }
        whole_file::write(&path, &serde_json::to_vec_pretty(&all)?)
    }

    pub fn save(&self, folder: &Path) -> std::io::Result<()> {
        whole_file::write(&folder.join(FILE), &serde_json::to_vec_pretty(self)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_what_it_understands() {
        let text = br#"{"zoom": 1.5, "webgl": "sometimes", "appearance": "dark", "of_a_newer_version": [1], "ad_blocking": false, "start_asleep": true}"#;
        let settings = Settings::read(text).unwrap();
        assert_eq!(settings.zoom, Some(1.5));
        assert_eq!(settings.webgl, None);
        assert_eq!(settings.appearance, Some(Appearance::Dark));
        assert_eq!(settings.ad_blocking, Some(false));
        assert!(settings.start_asleep);
        assert!(Settings::read(b"{").is_err());
    }

    #[test]
    fn what_sites_may_do() {
        let mut settings = Settings::default();
        settings.set_permission("a.test", Kind::Location, Some(true));
        settings.set_permission("a.test", Kind::Location, Some(false));
        settings.set_permission("a.test", Kind::Camera, Some(true));
        assert!(settings.location_allowed_on.is_empty());
        assert_eq!(settings.location_blocked_on, ["a.test"]);
        let stored = settings.permissions();
        assert_eq!(stored.choice("a.test", Kind::Location), Some(false));
        assert_eq!(stored.choice("a.test", Kind::Camera), Some(true));
        assert_eq!(stored.choice("b.test", Kind::Camera), None);
        settings.set_permission("a.test", Kind::Location, None);
        assert_eq!(settings.permissions().choice("a.test", Kind::Location), None);
    }

    #[test]
    fn remembers_the_window() {
        let folder = std::env::temp_dir().join(format!("sanderling-window-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        // It does not take the place of the first start.
        Settings::save_window(&folder, Some((900.0, 700.0)), false).unwrap();
        assert_eq!(Settings::load(&folder), None);

        std::fs::write(folder.join(FILE), r#"{"zoom": 1.5}"#).unwrap();
        Settings::save_window(&folder, Some((900.0, 700.0)), false).unwrap();
        let mut expected = Settings {
            zoom: Some(1.5),
            window_size: Some((900.0, 700.0)),
            ..Settings::default()
        };
        assert_eq!(Settings::load(&folder), Some(expected.clone()));

        // Nobody has seen a size of its own, so the one from before stays.
        Settings::save_window(&folder, None, true).unwrap();
        expected.is_maximized = true;
        assert_eq!(Settings::load(&folder), Some(expected));

        // From a newer version.
        std::fs::write(folder.join(FILE), r#"{"zoom": 1.5, "unknown": 7}"#).unwrap();
        Settings::save_window(&folder, Some((900.0, 700.0)), false).unwrap();
        let text = std::fs::read(folder.join(FILE)).unwrap();
        let all: Map<String, Value> = serde_json::from_slice(&text).unwrap();
        assert_eq!(all["unknown"], 7);
        assert_eq!(all["window_size"], serde_json::json!([900.0, 700.0]));

        // With a mistake in it, which the user can still correct.
        let damaged = br#"{"zoom": 1.5,}"#;
        std::fs::write(folder.join(FILE), damaged).unwrap();
        assert!(Settings::save_window(&folder, Some((900.0, 700.0)), false).is_err());
        assert_eq!(std::fs::read(folder.join(FILE)).unwrap(), damaged);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn damaged() {
        let folder =
            std::env::temp_dir().join(format!("sanderling-settings-{}", std::process::id()));
        assert_eq!(Settings::load(&folder), None);
        let settings = Settings {
            zoom: Some(1.5),
            ..Settings::default()
        };
        settings.save(&folder).unwrap();
        assert_eq!(Settings::load(&folder), Some(settings.clone()));

        // As older versions could leave it.
        std::fs::write(folder.join(FILE), "").unwrap();
        assert_eq!(Settings::load(&folder), Some(Settings::default()));
        std::fs::write(folder.join(FILE), r#"{"zoom": 1.5"#).unwrap();
        assert_eq!(Settings::load(&folder), Some(Settings::default()));
        settings.save(&folder).unwrap();
        let aside = std::fs::read(folder.join(DAMAGED)).unwrap();
        assert_eq!(aside, br#"{"zoom": 1.5"#);
        assert_eq!(Settings::load(&folder), Some(settings));
        std::fs::remove_dir_all(folder).unwrap();
    }
}
