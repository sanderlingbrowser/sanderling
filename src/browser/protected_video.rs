//! Let an installed browser play protected titles in its own app window.
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use sanderling::ad_block::site;
use url::Url;
#[cfg(windows)]
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

use super::Browser;
use super::bookmark_bar::Choice;
#[cfg(windows)]
use crate::docked::{Docked, Place};
use crate::menu::Row;
use crate::private;
use crate::tabs::TabId;

/// How long the note about a protected film shows.
const NOTE_FOR: Duration = Duration::from_secs(20);
/// Longer names of sites would leave no room for the rest.
const LONGEST_SITE: usize = 40;

/// What the user reads. `is_film` is whether the page has shown that it has such a film, and
/// `is_there` whether this computer has a browser for it.
fn note(site: Option<&str>, is_film: bool, is_there: bool) -> String {
    let site = site.filter(|site| site.chars().count() <= LONGEST_SITE);
    let place = site.map_or("on this page".to_owned(), |site| format!("on {site}"));
    let browser = match is_there {
        true => "another browser",
        false => "Chrome or Edge",
    };
    match is_film {
        true => format!("This video {place} is protected. It needs {browser}."),
        false => format!("Videos {place} are protected. They need {browser}."),
    }
}

// Construct a public address from known routes. Never forward the original query,
// fragment, credentials, or a page-supplied redirect to another browser.
fn destination(url: &Url, private: bool) -> Option<String> {
    if private
        || url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let path = url.path().trim_end_matches('/');
    match url.host_str()? {
        "netflix.com" | "www.netflix.com" => {
            let home = "https://www.netflix.com";
            if path.is_empty() {
                return Some(format!("{home}/"));
            }
            let number =
                |id: &str| (1..=12).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit());
            if path == "/browse" {
                if let Some((_, id)) = url.query_pairs().find(|(key, _)| key == "jbv") {
                    return number(&id).then(|| format!("{home}/title/{id}"));
                }
                return Some(format!("{home}/browse"));
            }
            let (route, id) = without_locale(path).strip_prefix('/')?.split_once('/')?;
            if !matches!(route, "watch" | "title") || !number(id) {
                return None;
            }
            Some(format!("{home}/{route}/{id}"))
        }
        "www.disneyplus.com" | "disneyplus.com" => {
            // The page of a title, or the film or episode itself. Older links have "video".
            let (route, id) = ["/browse/entity-", "/play/", "/video/"]
                .into_iter()
                .find_map(|route| Some((route, without_locale(path).strip_prefix(route)?)))?;
            let mut parts = id.split('-');
            for size in [8, 4, 4, 4, 12] {
                let part = parts.next()?;
                if part.len() != size || !part.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return None;
                }
            }
            parts
                .next()
                .is_none()
                .then(|| format!("https://www.disneyplus.com{route}{id}"))
        }
        _ => None,
    }
}

/// Both services put a country in front of some addresses, or a country and a language: `/gb/title/…`,
/// `/de-en/title/…`. The player does without: the service picks the one of the account.
fn without_locale(path: &str) -> &str {
    let Some((first, _)) = path.strip_prefix('/').and_then(|rest| rest.split_once('/')) else {
        return path;
    };
    let is_locale = first
        .split('-')
        .all(|part| part.len() == 2 && part.bytes().all(|b| b.is_ascii_alphabetic()))
        && first.len() <= 5;
    if is_locale {
        &path[1 + first.len()..]
    } else {
        path
    }
}

/// Whether this is a page of one of the services above, wherever on it.
fn is_of_service(url: &Url) -> bool {
    let hosts = [
        "netflix.com",
        "www.netflix.com",
        "disneyplus.com",
        "www.disneyplus.com",
    ];
    url.scheme() == "https" && url.host_str().is_some_and(|host| hosts.contains(&host))
}

fn player() -> Option<(&'static str, PathBuf)> {
    #[cfg(windows)]
    let candidates = ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .filter(|root| root.is_absolute())
        .flat_map(|root| {
            [
                ("Edge", root.join("Microsoft/Edge/Application/msedge.exe")),
                ("Chrome", root.join("Google/Chrome/Application/chrome.exe")),
            ]
        });
    #[cfg(target_os = "macos")]
    let candidates = std::iter::once(PathBuf::from("/Applications"))
        .chain(
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|p| p.join("Applications")),
        )
        .flat_map(|root| {
            [
                (
                    "Chrome",
                    root.join("Google Chrome.app/Contents/MacOS/Google Chrome"),
                ),
                (
                    "Edge",
                    root.join("Microsoft Edge.app/Contents/MacOS/Microsoft Edge"),
                ),
            ]
        });
    #[cfg(not(any(windows, target_os = "macos")))]
    let candidates = [
        ("Chrome", "/usr/bin/google-chrome-stable"),
        ("Chrome", "/usr/bin/google-chrome"),
        ("Chrome", "/opt/google/chrome/google-chrome"),
        ("Edge", "/usr/bin/microsoft-edge-stable"),
    ]
    .into_iter()
    .map(|(name, path)| (name, PathBuf::from(path)));
    candidates.into_iter().find(|(_, path)| path.is_file())
}

fn player_command(path: PathBuf, target: &str) -> Command {
    let mut command = Command::new(path);
    command
        .arg(format!("--app={target}"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

impl Browser {
    fn player_target(&self) -> Option<(TabId, String)> {
        if self.is_address_focused && self.is_address_edited {
            return None;
        }
        Some((
            self.tabs.id_at(self.tabs.active_index())?,
            destination(&self.tabs.url()?, private::is_private())?,
        ))
    }

    /// Tells the user, once for each page, why its film does not play. Many pages ask for keys
    /// without having such a film: the user only hears of it if there is one, or if it is a page of a
    /// service that has no others.
    pub(super) fn update_protected_note(&mut self, is_switched: bool) {
        // It is about a page that is no longer there.
        if self.shows_film_note() && (is_switched || !self.tabs.has_told_of_protected()) {
            self.close_pop_up_notice();
        }
        let Some(news) = self.tabs.protected_news() else {
            return;
        };
        let url = self.tabs.url();
        // Without the address that is being typed, which has nothing to do with it.
        let target = url
            .as_ref()
            .and_then(|url| destination(url, private::is_private()));
        let is_service = url.as_ref().is_some_and(is_of_service);
        // It plays already.
        #[cfg(windows)]
        if self
            .film
            .as_ref()
            .is_some_and(|(film, _)| self.tabs.index_of(*film) == Some(self.tabs.active_index()))
        {
            return;
        }
        // Another notice stays until it has gone or has an answer.
        if !(news.is_needed || is_service) || self.notice.is_some() {
            return;
        }
        self.tabs.tell_of_protected();
        let player = player();
        let site = url.as_ref().and_then(site);
        let text = note(site.as_deref(), news.is_needed, player.is_some());
        let tab = self.tabs.id_at(self.tabs.active_index());
        let button = match (player, target, tab) {
            (Some((name, _)), Some(target), Some(tab)) => {
                Some((format!("Open {name}"), Choice::Watch(tab, target)))
            }
            _ => None,
        };
        let (labels, choices) = match &button {
            Some((label, choice)) => (vec![label.as_str()], vec![choice.clone()]),
            None => (vec!["OK"], Vec::new()),
        };
        self.show_for(NOTE_FOR, true, &text, labels, choices);
    }

    pub(super) fn offer_player(&self, rows: &mut Vec<Row<Choice>>) {
        let Some((tab, target)) = self.player_target() else {
            return;
        };
        let row = match player() {
            Some((name, _)) => Row::new(
                &format!("Watch in {name} player window"),
                Choice::Watch(tab, target),
            ),
            None => Row::new("Playback needs Chrome or Edge", None),
        };
        rows.insert(0, Row::separator());
        rows.insert(0, row);
    }

    pub(super) fn watch(&mut self, tab: TabId, target: String) {
        // A menu may outlive its page.
        if self.player_target() != Some((tab, target.clone())) {
            return;
        }
        if let Some((_, path)) = player() {
            #[cfg(windows)]
            let film = self.expect_film(&path, &target);
            if let Ok(child) = player_command(path, &target).spawn() {
                #[cfg(windows)]
                {
                    // One that is there already closes.
                    self.film = film.map(|film| (tab, film));
                }
                #[cfg(unix)]
                std::thread::spawn(move || {
                    let mut child = child;
                    child.wait()
                });
                #[cfg(not(unix))]
                drop(child);
                return;
            }
        }
        let scale = self.window.scale_factor();
        let anchor = self.with_view(|view, _| crate::strip::scaled(view.menu_area(), scale));
        self.open_menu(
            vec![Row::new("Could not open the player window", None)],
            anchor,
            false,
        );
    }
}

#[cfg(not(windows))]
impl Browser {
    /// Elsewhere, the other browser's window stands by itself.
    pub(super) fn tick_film(&mut self) -> Option<Instant> {
        None
    }
}

#[cfg(windows)]
impl Browser {
    fn expect_film(&self, program: &std::path::Path, target: &str) -> Option<Docked> {
        let host = Url::parse(target).ok()?;
        let owner = self.handle()?;
        Some(Docked::expect(owner, program.into(), host.host_str()?))
    }

    fn handle(&self) -> Option<windows_sys::Win32::Foundation::HWND> {
        match self.window.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(handle) => Some(handle.hwnd.get() as _),
            _ => None,
        }
    }

    /// Keeps the film over its page. Returns when to come again.
    pub(super) fn tick_film(&mut self) -> Option<Instant> {
        let (tab, _) = self.film.as_ref()?;
        let index = self.tabs.index_of(*tab);
        let is_in_front = index == Some(self.tabs.active_index());
        // It closes with its tab, and when the user goes to another site there.
        if index.is_none() || is_in_front && !self.tabs.url().as_ref().is_some_and(is_of_service) {
            self.film = None;
            return None;
        }
        let place = (is_in_front && !self.has_something_over_page())
            .then(|| self.film_place())
            .flatten();
        let (_, film) = self.film.as_mut()?;
        let next = film.tick(place);
        if next.is_none() {
            self.film = None;
        }
        next
    }

    fn film_place(&self) -> Option<Place> {
        let corner = self.window.inner_position().ok()?;
        let (inside, size) = self.tabs.page_rect();
        Some(Place {
            left: corner.x + inside.x as i32,
            top: corner.y + inside.y as i32,
            width: size.width as i32,
            height: size.height as i32,
        })
    }

    /// Our menus and windows are drawn in the window, where the film would cover them.
    fn has_something_over_page(&mut self) -> bool {
        self.popup.is_some()
            || self.download_list.is_some()
            || self.editor.is_some()
            || !self.menus.is_empty()
            || self.suggestions.is_some()
            || self.extension_card.is_some()
            || self.find_bar.is_some()
            || self.notice.is_some()
            || self.import.is_some()
            || self.capture_dialog.is_some()
            || self.printing.is_some()
            || self.password_window().is_some()
            || super::overlay(&mut self.overlays, &self.tabs).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn target(input: &str) -> Option<String> {
        destination(&Url::parse(input).unwrap(), false)
    }

    #[test]
    fn notes() {
        let long = "a".repeat(41);
        for (site, is_film, is_there, expected) in [
            (
                Some("netflix.com"),
                false,
                true,
                "Videos on netflix.com are protected. They need another browser.",
            ),
            (
                Some("example.com"),
                true,
                false,
                "This video on example.com is protected. It needs Chrome or Edge.",
            ),
            (
                Some(&long),
                true,
                true,
                "This video on this page is protected. It needs another browser.",
            ),
        ] {
            assert_eq!(note(site, is_film, is_there), expected);
        }
    }

    #[test]
    fn private_windows_never_offer_playback() {
        let url = Url::parse("https://www.netflix.com/watch/123").unwrap();
        assert_eq!(destination(&url, true), None);
    }

    #[test]
    fn app_window_uses_a_single_argument() {
        let url = target("https://www.netflix.com/title/123?src=x#more").unwrap();
        for executable in [
            "C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe",
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/usr/bin/google-chrome-stable",
        ] {
            let command = player_command(executable.into(), &url);
            assert_eq!(command.get_program(), executable);
            assert!(
                command
                    .get_args()
                    .eq(["--app=https://www.netflix.com/title/123"])
            );
        }
    }

    #[test]
    fn public_title_only() {
        for (input, expected) in [
            (
                "https://netflix.com/watch/123?token=secret#more",
                "https://www.netflix.com/watch/123",
            ),
            (
                "https://www.netflix.com/gb/title/123/",
                "https://www.netflix.com/title/123",
            ),
            (
                "https://www.netflix.com/de-en/title/123",
                "https://www.netflix.com/title/123",
            ),
            (
                "https://www.netflix.com/browse?x=test&jbv=123",
                "https://www.netflix.com/title/123",
            ),
            (
                "https://www.netflix.com/browse",
                "https://www.netflix.com/browse",
            ),
            (
                "https://www.disneyplus.com/play/12345678-1234-1234-abcd-123456789abc?src=ad",
                "https://www.disneyplus.com/play/12345678-1234-1234-abcd-123456789abc",
            ),
            (
                "https://www.disneyplus.com/en-gb/play/12345678-1234-1234-abcd-123456789abc",
                "https://www.disneyplus.com/play/12345678-1234-1234-abcd-123456789abc",
            ),
            (
                "https://www.disneyplus.com/browse/entity-12345678-1234-1234-abcd-123456789abc?x=y",
                "https://www.disneyplus.com/browse/entity-12345678-1234-1234-abcd-123456789abc",
            ),
            (
                "https://www.disneyplus.com/video/12345678-1234-1234-abcd-123456789abc",
                "https://www.disneyplus.com/video/12345678-1234-1234-abcd-123456789abc",
            ),
        ] {
            assert_eq!(target(input).as_deref(), Some(expected));
        }
    }

    #[test]
    fn unrelated_or_private_links() {
        for input in [
            "http://netflix.com/watch/123",
            "https://netflix.com.example.org/watch/123",
            "https://user@netflix.com/watch/123",
            "https://netflix.com:8443/watch/123",
            "https://netflix.com/login/watch/456",
            "https://netflix.com/login",
            "https://netflix.com/watch/a%20b",
            "https://netflix.com/browse?jbv=123%2F456",
            "https://disneyplus.com/play/short",
            "https://netflix.com/de-en-xx/title/123",
            "https://netflix.com/gb/gb/title/123",
            "https://netflix.com//title/123",
            "https://disneyplus.com/browse/page-12345678-1234-1234-abcd-123456789abc",
            "https://disneyplus.com/account/play/12345678-1234-1234-abcd-123456789abc",
        ] {
            assert_eq!(target(input), None, "{input}");
        }
    }
}
