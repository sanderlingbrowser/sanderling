//! What the page with the settings shows and changes. See `crate::settings_page` for the page.

use std::path::Path;
use std::sync::PoisonError;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sanderling::ad_block::site;
use sanderling::downloads;
use sanderling::extensions::Tabs as _;
use sanderling::spelling;
use serde::Deserialize;
use serde_json::{Value, json};
use servo::{EventLoopWaker as _, Sites};
use url::Url;
use winit::event_loop::ActiveEventLoop;

use super::leaving::Leaving;
use super::reading_aloud::reader_of;
use super::starting;
use super::updating::{MOVE_IT, status_line};
use super::windows::Shared;
use super::{App, Browser, own_key};
use crate::appearance::Appearance;
use crate::permissions::{self, Kind};
use crate::settings::{OnDisk, Spelling};
use crate::settings_page::{Asker, Question, address, is_own, is_settings};
use crate::updates::{Status, name_of_this_version};
use crate::profiles::Look;
use crate::{address as addresses, default_browser, files, private, profiles};

/// Has the page ask for everything again. Does nothing in one that is still loading.
const REFRESH: &str = "window.refresh && window.refresh()";

/// Whether it was found out that this is the default browser now, or not any more.
static IS_DEFAULT_BROWSER_NEWS: AtomicBool = AtomicBool::new(false);

/// What the page asks for. Most are answered with what is now set.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Wish {
    Get,
    Set(Change),
    /// Adds a site or a page to a list, or takes it out.
    Add(List, String),
    Remove(List, String),
    /// What a site may do. None is that it has to ask. It is an address that the user has typed, or
    /// a site that the page has shown.
    Permit(String, Kind, Option<bool>),
    /// Takes away all that was decided for a site.
    ResetSite(String),
    /// What sites keep on this computer.
    Sites,
    /// Deletes what a site keeps. None is all of them.
    Forget(Option<String>),
    /// By its number.
    RemovePasskey(String),
    ClearCache,
    /// Of the last seconds. None is all of it.
    ClearHistory(Option<u64>),
    ChooseDownloads,
    BecomeDefaultBrowser,
    Import,
    Extensions,
    /// Those of other browsers.
    ExtensionMoves,
    /// What to do with one, see `extension_wish`.
    Extension(Value),
    /// The user's own key for a large model.
    OwnKey(own_key::Wish),
    CheckForUpdates,
    /// Opens the page with what is new.
    ShowNews,
    Restart,
    /// Makes a profile and opens it.
    AddProfile(Look),
    ChangeProfile(String, Look),
    /// How far the avatars are that the user has described.
    Avatars,
    /// Makes more of them, from these words.
    DescribeAvatar(String),
    StopAvatars,
    /// The pictures of one, by its number.
    AvatarPicture(String),
    /// Fetches what makes them. The user has agreed to that.
    DownloadAvatars,
    StopAvatarDownload,
    OpenProfile(String),
    /// With everything in it.
    RemoveProfile(String),
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Change {
    /// None is Brave Search.
    Search(Option<String>),
    Appearance(Option<Appearance>),
    BookmarksBar(bool),
    VerticalTabs(bool),
    Companion(bool),
    TabsInOrder(bool),
    SystemFrame(bool),
    /// None is the language of the system.
    Spelling(Option<Spelling>),
    /// One of `sanderling_voice::voices`, by its id.
    ReadingVoice(String),
    ReadingSpeed(f32),
    Zoom(f32),
    InterfaceSize(f64),
    ReopenTabs(bool),
    StartAsleep(bool),
    AdBlocking(bool),
    PopUpBlocking(bool),
    PrivacyControl(bool),
    KeepHistory(bool),
    GuessLinks(bool),
    Mood(bool),
    /// An empty one is none.
    Name(String),
    GmailAhead(bool),
    MachineCodeOnDisk(bool),
    UsageReport(bool),
    /// 0 is never.
    SleepAfterMinutes(f32),
    Webgl(bool),
    HardwareDecoding(bool),
    Sandbox(bool),
    Updates(bool),
    WhatsNew(bool),
    ExtensionUpdates(bool),
    /// Whether sites may ask for it.
    LocationQuestions(bool),
    NotificationQuestions(bool),
}

/// Whether the page for somebody new may set it.
pub(super) fn is_for_welcome(change: &Change) -> bool {
    matches!(
        change,
        Change::Search(_)
            | Change::Appearance(_)
            | Change::BookmarksBar(_)
            | Change::VerticalTabs(_)
            | Change::Zoom(_)
            | Change::InterfaceSize(_)
            | Change::ReopenTabs(_)
            | Change::KeepHistory(_)
            | Change::GmailAhead(_)
            | Change::UsageReport(_)
            | Change::SleepAfterMinutes(_)
            | Change::LocationQuestions(_)
            | Change::NotificationQuestions(_)
            | Change::Name(_)
    )
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum List {
    StartPages,
    AdsAllowedOn,
    PopUpsAllowedOn,
    LocalNetworkAllowedOn,
    /// Not sites, but the user's own words.
    OwnWords,
}

/// Those that Sanderling keeps itself. Null where the system does.
fn passkeys() -> Value {
    #[cfg(windows)]
    return Value::Null;
    #[cfg(not(windows))]
    {
        let all = super::passkeys::kept();
        let all = all.iter().map(|passkey| {
            json!({
                "id": sanderling_passkeys::base64url(&passkey.id),
                "site": passkey.site,
                "name": passkey.name(),
                "made_at": passkey.made_at,
            })
        });
        Value::Array(all.collect())
    }
}

impl App {
    /// Answers what pages with the settings have asked, and tells them if something has changed.
    pub(super) fn answer_settings_pages(
        &mut self,
        event_loop: &ActiveEventLoop,
        shared: &Shared,
        has_update_news: bool,
    ) {
        while let Ok(question) = shared.questions.try_recv() {
            if question.from == Asker::Memory {
                // About the tabs of all windows.
                self.answer_memory(event_loop, shared, question);
                continue;
            }
            let window = self
                .windows
                .iter_mut()
                .find(|window| window.tabs.has(question.tab));
            match window {
                Some(window) => window.answer(question),
                None => question.answer(json!({ "error": "The tab has closed." })),
            }
        }
        let has_news = IS_DEFAULT_BROWSER_NEWS.swap(false, Ordering::AcqRel) || has_update_news;
        if shared.are_settings_stale.take() || has_news {
            let pages = self.windows.iter().flat_map(|window| window.tabs.all());
            for page in pages.filter(|page| page.url().is_some_and(|url| is_own(&url))) {
                page.evaluate_javascript(REFRESH, |_| {});
            }
        }
    }
}

impl Browser {
    /// Shows a part of the settings, such as "privacy". An empty name is the start, or the
    /// part that is open already.
    pub(super) fn open_settings(&mut self, part: &str) {
        let url = address(part);
        if private::is_private() {
            return self.open_window(Some(url), false);
        }
        let is_settings = |index: &usize| self.tabs.url_at(*index).is_some_and(|url| is_settings(&url));
        let open = (0..self.tabs.count()).find(is_settings);
        if let Some(index) = open {
            self.tabs.activate(index);
            if part.is_empty() || self.tabs.url().as_ref() == Some(&url) {
                return;
            }
        }
        let is_free = open.is_some() || self.tabs.url().is_none();
        self.go(url, !is_free, true);
    }

    fn answer(&mut self, question: Question) {
        match question.from {
            Asker::Settings => {}
            Asker::Report => return self.answer_report(question),
            Asker::Reader => return self.answer_reader(question),
            Asker::Welcome => return self.answer_welcome(question),
            Asker::Focus => return self.answer_focus(question),
            // About all windows, so `App` has answered it.
            Asker::Memory => return,
        }
        let answer = match Wish::deserialize(&question.content) {
            Ok(Wish::Get) => {
                self.refresh_default_browser();
                self.settings_state()
            }
            Ok(Wish::Sites) => self.stored_sites(),
            Ok(Wish::Extensions) => self.extension_list(),
            Ok(Wish::ExtensionMoves) => self.extension_moves(),
            Ok(
                wish @ (Wish::Avatars
                | Wish::DescribeAvatar(_)
                | Wish::StopAvatars
                | Wish::AvatarPicture(_)
                | Wish::DownloadAvatars
                | Wish::StopAvatarDownload),
            ) => self.answer_about_avatars(wish),
            Ok(Wish::OwnKey(wish)) => match self.own_key_wish(question.tab, wish) {
                Ok(()) => self.settings_state(),
                Err(error) => json!({ "error": error }),
            },
            Ok(wish) => match self.fulfil(wish) {
                Ok(()) => self.settings_state(),
                Err(error) => json!({ "error": error }),
            },
            Err(error) => json!({ "error": error.to_string() }),
        };
        question.answer(answer);
    }

    fn answer_about_avatars(&self, wish: Wish) -> Value {
        let Some(avatars) = &self.shared.avatars else {
            return json!({ "error": "Nothing can be kept here." });
        };
        match wish {
            Wish::DescribeAvatar(words) => {
                if let Err(no) = avatars.describe(&words) {
                    // No error, as the page shows it next to the words and not at the top.
                    return json!({ "refusal": { "text": no.text, "idea": no.idea } });
                }
            }
            Wish::AvatarPicture(id) => return avatars.picture(&id),
            Wish::StopAvatars => avatars.stop(),
            Wish::DownloadAvatars => avatars.studio.download(),
            Wish::StopAvatarDownload => avatars.studio.stop_download(),
            _ => {}
        }
        avatars.state()
    }

    /// Adds the figure itself, as the page only knows its number.
    fn with_figure(&self, mut look: Look) -> Look {
        let avatars = self.shared.avatars.as_ref();
        let id = look.avatar.as_deref();
        look.figure = id.and_then(|id| avatars.and_then(|avatars| avatars.file(id)));
        look
    }

    fn fulfil(&mut self, wish: Wish) -> Result<(), String> {
        match wish {
            // The others have answers of their own.
            Wish::Get | Wish::Sites | Wish::Extensions | Wish::ExtensionMoves | Wish::OwnKey(_) => {}
            Wish::Avatars | Wish::DescribeAvatar(_) | Wish::StopAvatars => {}
            Wish::AvatarPicture(_) | Wish::DownloadAvatars | Wish::StopAvatarDownload => {}
            Wish::Extension(wish) => self.extension_wish(&wish),
            Wish::Set(change) => self.change_setting(change),
            Wish::Add(list, typed) => self.add_to_list(list, &typed)?,
            Wish::Remove(list, entry) => self.remove_from_list(list, &entry),
            Wish::Permit(typed, kind, choice) => self.permit(&typed, kind, choice)?,
            Wish::ResetSite(site) => {
                for kind in Kind::ALL {
                    self.set_permission(&site, kind, None);
                }
            }
            Wish::Forget(name) => {
                // Sites could tell by them who has been there before.
                crate::capture::forget_names();
                // It would hold on to that, and has no tab that could be closed.
                if name.as_deref().is_none_or(|name| name.ends_with("google.com")) {
                    self.tabs.end_ahead();
                }
                let sites = name.map_or(Sites::All, |name| Sites::Named(vec![name]));
                if !self.servo.site_data_manager().forget(&sites) {
                    return Err(
                        "Not everything could be deleted. Close the site's tabs and try again."
                            .into(),
                    );
                }
            }
            #[cfg(not(windows))]
            Wish::RemovePasskey(id) => super::passkeys::remove(&id)?,
            // That does it itself.
            #[cfg(windows)]
            Wish::RemovePasskey(_) => {}
            Wish::ClearCache => self.servo.network_manager().clear_cache(),
            Wish::ClearHistory(seconds) => self.clear_history(seconds.map(Duration::from_secs)),
            Wish::ChooseDownloads => self.choose_downloads(),
            Wish::BecomeDefaultBrowser => {
                default_browser::become_default()?;
                self.refresh_default_browser();
            }
            Wish::Import => self.show_import(),
            Wish::CheckForUpdates => self.check_for_updates(),
            Wish::ShowNews => self.show_news(),
            Wish::Restart => self.leave(Leaving::Restart),
            Wish::AddProfile(look) => {
                let id = profiles::add(&self.with_figure(look), &self.settings)?;
                self.refresh_profiles();
                profiles::open(&id)?;
            }
            Wish::ChangeProfile(id, look) => {
                profiles::change(&id, &self.with_figure(look))?;
                self.refresh_profiles();
            }
            Wish::OpenProfile(id) => profiles::open(&id)?,
            Wish::RemoveProfile(id) => {
                let result = profiles::remove(&id);
                self.refresh_profiles();
                result?;
            }
        }
        Ok(())
    }

    /// Only those that differ from what is set. Two clicks in a row must not undo each other.
    pub(super) fn change_setting(&mut self, change: Change) {
        match change {
            Change::Search(engine) => self.search_with(engine),
            Change::Appearance(appearance) => self.appear(appearance),
            Change::BookmarksBar(is_on) => {
                let shows = self.bookmarks.as_ref().map(|all| all.shows_bar());
                if shows.is_some_and(|shows| shows != is_on) {
                    self.toggle_bar();
                }
            }
            Change::VerticalTabs(is_on) => {
                if self.settings.vertical_tabs != is_on {
                    self.toggle_vertical_tabs();
                }
            }
            Change::Companion(is_on) => self.set_companion(is_on),
            Change::TabsInOrder(is_on) => {
                self.settings.tabs_in_order = is_on;
                self.save_settings();
            }
            Change::SystemFrame(is_on) => {
                self.settings.system_frame = is_on;
                self.save_settings();
                self.arrange_frame();
            }
            Change::Zoom(zoom) => {
                let before = self.tabs.zoom.get();
                self.settings.zoom = Some(zoom.clamp(0.25, 5.0));
                self.zoom_pages(before);
                self.save_settings();
            }
            Change::InterfaceSize(size) => {
                self.settings.interface_size = (size != 1.0).then_some(size);
                self.resize_interface();
                self.save_settings();
            }
            Change::ReopenTabs(is_on) => {
                self.settings.reopen_tabs = is_on;
                self.save_settings();
            }
            Change::StartAsleep(is_on) => {
                self.settings.start_asleep = is_on;
                self.save_settings();
            }
            Change::AdBlocking(is_on) => {
                self.settings.ad_blocking = (!is_on).then_some(false);
                self.ad_choices_changed();
            }
            Change::PopUpBlocking(is_on) => {
                self.settings.pop_up_blocking = (!is_on).then_some(false);
                self.pop_up_choices_changed();
            }
            Change::Spelling(wanted) => {
                self.settings.spelling = wanted;
                spelling::set_language(self.settings.spelling_language());
                self.servo.spelling_changed();
                self.save_settings();
            }
            Change::ReadingVoice(id) => {
                self.settings.reading_voice = Some(id);
                self.choose_voice();
                self.save_settings();
            }
            Change::ReadingSpeed(speed) => {
                let speed = speed.clamp(0.5, 2.0);
                self.settings.reading_speed = (speed != 1.0).then_some(speed);
                self.choose_voice();
                self.save_settings();
            }
            Change::PrivacyControl(is_on) => {
                self.settings.privacy_control = (!is_on).then_some(false);
                self.servo.turn_privacy_control(is_on);
                self.save_settings();
            }
            Change::KeepHistory(is_on) => {
                self.settings.keep_history = (!is_on).then_some(false);
                self.save_settings();
            }
            Change::UsageReport(is_on) => self.count_usage(is_on),
            Change::Mood(is_on) => {
                self.settings.mood = (!is_on).then_some(false);
                self.settings.mood_asked_on = None;
                crate::mood::turn(is_on);
                self.save_settings();
                self.follow_mood();
            }
            Change::Name(name) => {
                self.settings.name = starting::name_from(&name);
                self.save_settings();
                self.update_start_page();
            }
            Change::GuessLinks(is_on) => {
                self.settings.guess_links = (!is_on).then_some(false);
                net::link_guesses::turn(is_on);
                self.save_settings();
            }
            Change::GmailAhead(is_on) => {
                self.settings.gmail_ahead = is_on;
                self.tabs.want_ahead(is_on);
                self.save_settings();
            }
            Change::MachineCodeOnDisk(is_on) => {
                self.settings.machine_code_on_disk = (!is_on).then_some(OnDisk::Nothing);
                if !is_on {
                    servo::stop_keeping_machine_code();
                }
                self.save_settings();
            }
            Change::SleepAfterMinutes(minutes) => {
                self.settings.sleep_after_minutes = Some(minutes.max(0.0));
                self.tabs.sleep_after.set(self.settings.sleep_after());
                self.save_settings();
            }
            Change::Webgl(is_on) => {
                self.settings.webgl = (!is_on).then_some(false);
                self.save_settings();
            }
            Change::HardwareDecoding(is_on) => {
                self.settings.hardware_decoding = (!is_on).then_some(false);
                sanderling_media::set_hardware_decoding(is_on);
                self.save_settings();
            }
            Change::Sandbox(is_on) => {
                // The page offers no way to turn it off.
                if is_on {
                    self.settings.sandbox = None;
                    self.save_settings();
                }
            }
            Change::ExtensionUpdates(is_on) => {
                if let Some(updater) = &self.shared.extension_updates {
                    updater.turn(is_on);
                }
                self.settings.extension_updates = (!is_on).then_some(false);
                self.save_settings();
            }
            Change::LocationQuestions(is_on) => {
                self.settings.location_questions = (!is_on).then_some(false);
                self.permissions_changed();
            }
            Change::NotificationQuestions(is_on) => {
                self.settings.notification_questions = (!is_on).then_some(false);
                self.permissions_changed();
            }
            Change::WhatsNew(is_on) => {
                self.settings.whats_new = (!is_on).then_some(false);
                self.save_settings();
            }
            Change::Updates(is_on) => {
                let updates = self.shared.updates.as_ref();
                if updates.is_some_and(|updates| updates.is_on() != is_on) {
                    self.toggle_updates();
                }
            }
        }
    }

    /// Puts the browser's own interface into the size that is set. Pages stay as large as they are.
    pub(super) fn resize_interface(&mut self) {
        if self.window.set_interface_size(self.settings.interface_size()) {
            self.scale_changed();
        }
    }

    /// Gives pages the usual size of now, except those that the user has made larger or smaller.
    pub(super) fn zoom_pages(&self, before: f32) {
        let zoom = self.settings.zoom.unwrap_or(1.0);
        self.tabs.zoom.set(zoom);
        for page in self.tabs.all() {
            if zoom != before && page.page_zoom() == before {
                page.set_page_zoom(zoom);
            }
        }
    }

    fn list(&mut self, list: List) -> &mut Vec<String> {
        match list {
            List::AdsAllowedOn => &mut self.settings.ads_allowed_on,
            List::PopUpsAllowedOn => &mut self.settings.pop_ups_allowed_on,
            List::LocalNetworkAllowedOn => &mut self.settings.local_network_allowed_on,
            List::StartPages | List::OwnWords => unreachable!("these are no sites"),
        }
    }

    fn add_to_list(&mut self, list: List, typed: &str) -> Result<(), String> {
        if matches!(list, List::OwnWords) {
            if !spelling::add(typed) {
                return Err("This is not a single word.".into());
            }
            self.servo.spelling_changed();
            self.shared.are_settings_stale.set(true);
            return Ok(());
        }
        let url = addresses::parse(typed)
            .filter(|_| addresses::search_for(typed).is_none())
            .ok_or("This is not an address.")?;
        if matches!(list, List::StartPages) {
            if !self.settings.start_pages.contains(&url) {
                self.settings.start_pages.push(url);
                self.save_settings();
            }
            return Ok(());
        }
        let site = site(&url).ok_or("This is not the address of a site.")?;
        let sites = self.list(list);
        if !sites.contains(&site) {
            sites.push(site);
            self.list_changed(list);
        }
        Ok(())
    }

    fn permit(&mut self, typed: &str, kind: Kind, choice: Option<bool>) -> Result<(), String> {
        if permissions::stored().by_site().contains_key(typed) {
            self.set_permission(typed, kind, choice);
            return Ok(());
        }
        let url = addresses::parse(typed)
            .filter(|_| addresses::search_for(typed).is_none())
            .ok_or("This is not an address.")?;
        // Others under the same domain can belong to anybody.
        let site = super::capture::site_for_settings(&url)
            .ok_or("Only sites with an address that starts with \"https:\" can have this.")?;
        self.set_permission(&site, kind, choice);
        Ok(())
    }

    fn remove_from_list(&mut self, list: List, entry: &str) {
        if matches!(list, List::OwnWords) {
            spelling::remove(entry);
            self.servo.spelling_changed();
            self.shared.are_settings_stale.set(true);
            return;
        }
        if matches!(list, List::StartPages) {
            let is_other = |url: &Url| url.as_str() != entry;
            self.settings.start_pages.retain(is_other);
        } else {
            self.list(list).retain(|site| site != entry);
        }
        self.list_changed(list);
    }

    fn list_changed(&mut self, list: List) {
        match list {
            List::StartPages | List::OwnWords => self.save_settings(),
            List::AdsAllowedOn => self.ad_choices_changed(),
            List::PopUpsAllowedOn => self.pop_up_choices_changed(),
            List::LocalNetworkAllowedOn => self.network_choices_changed(),
        }
    }

    /// The page is told if something has changed, such as in the settings of the system.
    pub(super) fn refresh_default_browser(&self) {
        let waker = self.waker.clone();
        default_browser::refresh(move || {
            IS_DEFAULT_BROWSER_NEWS.store(true, Ordering::Release);
            waker.wake();
        });
    }

    /// Opens the system's window for it. The folder comes back through `take_chosen_folder`.
    fn choose_downloads(&self) {
        let now = self.downloads.as_ref().map(|downloads| downloads.folder());
        let chosen = self.chosen_folder.clone();
        let waker = self.waker.clone();
        files::choose_folder(
            &self.window,
            now.as_deref().unwrap_or(Path::new("")),
            move |path| {
                *chosen.lock().unwrap_or_else(PoisonError::into_inner) = Some(path);
                waker.wake();
            },
        );
    }

    pub(super) fn take_chosen_folder(&mut self) {
        let chosen = self
            .chosen_folder
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(folder) = chosen {
            if let Some(downloads) = &self.downloads {
                downloads.set_folder(folder.clone());
            }
            self.settings.downloads = Some(folder);
            self.save_settings();
        }
    }

    fn stored_sites(&self) -> Value {
        let sites = self.servo.site_data_manager().stored_sites();
        let sites = sites.into_iter().map(|site| {
            json!({
                "name": site.name,
                "cookies": site.cookies,
                "has_data": site.has_data,
                "bytes": site.bytes,
            })
        });
        Value::Array(sites.collect())
    }

    pub(super) fn settings_state(&self) -> Value {
        let settings = &self.settings;
        let engines = addresses::SEARCH_ENGINES
            .map(|(name, address)| json!({ "name": name, "address": address }));
        let folder = (self.downloads.as_ref().map(|downloads| downloads.folder()))
            .or_else(downloads::folder);
        let updates = (self.shared.updates.as_ref()).filter(|updates| updates.is_possible());
        json!({
            "version": name_of_this_version(),
            "profiles": profiles::state(),
            "whats_new": settings.whats_new.unwrap_or(true),
            // Null where the system cannot be asked.
            "default_browser": default_browser::state(),
            "engines": engines,
            "search": settings.search,
            "appearance": settings.appearance,
            "bookmarks_bar": self.bookmarks.as_ref().is_some_and(|all| all.shows_bar()),
            "vertical_tabs": settings.vertical_tabs,
            "companion": settings.companion,
            "tabs_in_order": settings.tabs_in_order,
            "system_frame": settings.system_frame,
            "system_frame_waits": cfg!(not(target_os = "linux")),
            "spelling": settings.spelling,
            "voices": sanderling_voice::voices().iter().map(|voice| {
                (format!("{} ({})", voice.name, voice.about), voice.id)
            }).collect::<Vec<_>>(),
            "reading_voice": reader_of(settings),
            "reading_speed": settings.reading_speed.unwrap_or(1.0),
            "own_words": spelling::own_words(),
            "zoom": settings.zoom.unwrap_or(1.0),
            "interface_size": settings.interface_size(),
            "reopen_tabs": settings.reopen_tabs,
            "start_asleep": settings.start_asleep,
            "start_pages": settings.start_pages,
            "passkeys": passkeys(),
            "ad_blocking": self.ad_blocker.is_on(),
            "ads_allowed_on": settings.ads_allowed_on,
            "pop_up_blocking": self.tabs.blocks_pop_ups.get(),
            "pop_ups_allowed_on": settings.pop_ups_allowed_on,
            "privacy_control": settings.privacy_control.unwrap_or(true),
            "local_network_allowed_on": settings.local_network_allowed_on,
            "site_permissions": settings.permissions().by_site(),
            "location_questions": settings.location_questions.unwrap_or(true),
            "notification_questions": settings.notification_questions.unwrap_or(true),
            "keep_history": self.keeps_history(),
            "gmail_ahead": settings.gmail_ahead,
            "machine_code_on_disk": settings.machine_code_on_disk != Some(OnDisk::Nothing),
            "mood": settings.mood.unwrap_or(true),
            "name": settings.name.as_deref().unwrap_or_default(),
            "guess_links": settings.guess_links.unwrap_or(true),
            // Null in copies that do not count, which get no switch.
            "usage_report": self.can_count_usage().then(|| self.counts_usage()),
            "sleep_after_minutes": settings.sleep_after().map_or(0.0, |time| time.as_secs_f32() / 60.0),
            "webgl": settings.webgl.unwrap_or(true),
            "hardware_decoding": settings.hardware_decoding.unwrap_or(true),
            "sandbox": settings.sandbox.unwrap_or(true),
            "own_key": self.own_key_state(),
            "sealing": crate::sealing::state(),
            "downloads": folder,
            "can_import": self.data.is_some(),
            "extension_updates": self.shared.extension_updates.as_ref().map(|updater| json!({
                "is_on": updater.is_on(),
                "status": updater.describe(),
            })),
            // What the user can do, if that would help.
            "no_updates_hint": self.is_out_of_reach().then_some(MOVE_IT),
            "updates": updates.map(|updates| json!({
                "is_on": updates.is_on(),
                "status": status_line(updates),
                "is_ready": matches!(updates.status(), Status::Ready { .. }),
                "is_blocked": updates.is_blocked(),
                // A restart would end them.
                "is_busy": self.downloads_view.is_some_and(|view| view.is_running),
            })),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wishes() {
        let read = |text: &str| serde_json::from_str::<Wish>(text);
        assert!(matches!(read(r#""get""#), Ok(Wish::Get)));
        assert!(matches!(
            read(r#"{"set":{"appearance":null}}"#),
            Ok(Wish::Set(Change::Appearance(None)))
        ));
        assert!(matches!(
            read(r#"{"set":{"reading_voice":"hugh"}}"#),
            Ok(Wish::Set(Change::ReadingVoice(_)))
        ));
        assert!(matches!(
            read(r#"{"set":{"privacy_control":false}}"#),
            Ok(Wish::Set(Change::PrivacyControl(false)))
        ));
        assert!(matches!(
            read(r#"{"forget":"a.example"}"#),
            Ok(Wish::Forget(Some(_)))
        ));
        assert!(matches!(
            read(r#"{"set":{"start_asleep":true}}"#),
            Ok(Wish::Set(Change::StartAsleep(true)))
        ));
        assert!(matches!(
            read(r#"{"permit":["a.example","location",false]}"#),
            Ok(Wish::Permit(_, Kind::Location, Some(false)))
        ));
        assert!(matches!(
            read(r#"{"change_profile":["main",{"name":"A","color":"red","picture":""}]}"#),
            Ok(Wish::ChangeProfile(..))
        ));
        // A mistake must not become "all of them".
        assert!(read(r#"{"forget":1}"#).is_err());
        assert!(read(r#"{"set":{"webgl":"no"}}"#).is_err());
        assert!(read(r#"{"add":["start_pages","a.example"]}"#).is_ok());
    }
}
