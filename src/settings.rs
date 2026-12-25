//! What the user has chosen, kept from one start to the next. So far all of it comes from the
//! import of another browser's settings.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use url::Url;

use crate::printing::Paper;

const FILE: &str = "settings.json";

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Settings {
    /// The address of a search, with `address::WORDS` for the words. None is Brave Search.
    pub search: Option<String>,
    /// What opens when the browser starts. None of them is an empty tab.
    pub start_pages: Vec<Url>,
    /// Whether the tabs that were open when the browser closed open again when it starts.
    pub reopen_tabs: bool,
    /// Whether the tabs are in a list at the side, and not in a row at the top.
    pub vertical_tabs: bool,
    /// Whether that list shows only the icons.
    pub narrow_tabs: bool,
    /// How wide it is otherwise.
    pub tabs_width: Option<f64>,
    /// None is the system's folder for downloads.
    pub downloads: Option<PathBuf>,
    /// How large pages are, where 1 is normal.
    pub zoom: Option<f32>,
    /// How long a tab that is not looked at stays in memory. None is 10 minutes, and 0 for ever.
    pub sleep_after_minutes: Option<f32>,
    /// Whether ads and trackers are blocked. None is yes.
    pub ad_blocking: Option<bool>,
    /// The sites that may show ads anyway, such as `example.com`.
    pub ads_allowed_on: Vec<String>,
    /// Whether windows that pages open without a click are blocked. None is yes.
    pub pop_up_blocking: Option<bool>,
    /// The sites that may open them anyway, such as `example.com`.
    pub pop_ups_allowed_on: Vec<String>,
    /// The sites that may reach this computer and the network around it, such as `example.com`.
    /// Other sites on the internet cannot.
    pub local_network_allowed_on: Vec<String>,
    /// Whether pages can use WebGL. None is yes. For drivers that it does not work with.
    pub webgl: Option<bool>,
    /// Whether pages run in a sandbox, on Windows. None is yes. For computers where it does not
    /// work: without it, a page that takes over the engine can reach everything the user can.
    pub sandbox: Option<bool>,
    /// Whether the pages that the user goes to are kept. None is yes.
    pub keep_history: Option<bool>,
    /// Whether new versions are looked for and installed. None is yes.
    pub updates: Option<bool>,
    /// Whether Ctrl+Tab goes through the tabs as they stand, and not to the last used one.
    pub tabs_in_order: bool,
    /// Where pages were printed last. An empty name is a PDF file.
    pub printer: Option<String>,
    /// None is the usual one of the country.
    pub paper: Option<Paper>,
    /// Whether the backgrounds of pages are printed.
    pub print_backgrounds: bool,
}

impl Settings {
    /// Returns None when there are none yet, as on the first start.
    pub fn load(folder: &Path) -> Option<Self> {
        let text = std::fs::read(folder.join(FILE)).ok()?;
        // A damaged file must not keep the browser from starting.
        Some(Self::read(&text).unwrap_or_default())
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

    pub fn save(&self, folder: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(folder)?;
        std::fs::write(folder.join(FILE), serde_json::to_vec_pretty(self)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_what_it_understands() {
        let text = br#"{"zoom": 1.5, "webgl": "sometimes", "of_a_newer_version": [1], "ad_blocking": false}"#;
        let settings = Settings::read(text).unwrap();
        assert_eq!(settings.zoom, Some(1.5));
        assert_eq!(settings.webgl, None);
        assert_eq!(settings.ad_blocking, Some(false));
        assert!(Settings::read(b"{").is_err());
    }
}
