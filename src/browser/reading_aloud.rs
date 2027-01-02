//! Reads what is selected aloud, with a voice that runs on this computer, and shows a small bar to
//! pause and end it. Nothing is read or fetched before the user asks for it.

use std::borrow::Cow;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use sanderling_voice::{Phase, State, Voice, voices};
use servo::{Downloader, EventLoopWaker};
use url::Url;
use winit::event::MouseButton;

use super::Browser;
use crate::notice::{self, Notice, Wish};
use crate::settings::Settings;

const DOWNLOAD: &str = "Download";
const NOT_NOW: &str = "Not now";
const CANCEL: &str = "Cancel";
const PAUSE: &str = "Pause";
const RESUME: &str = "Resume";
const STOP: &str = "Stop";
const OK: &str = "OK";
/// What a click on the button goes through.
const SPEEDS: [f32; 6] = [1.0, 1.25, 1.5, 1.75, 2.0, 0.75];
/// The bar for reading aloud leaves this much room to the notice above it.
const GAP: f64 = 8.0;

/// The voice that all windows share. Private windows use the one that the others have fetched, as the
/// files say nothing about the user.
pub(super) fn voice(files: &Path, downloader: Downloader, waker: Box<dyn EventLoopWaker>) -> Voice {
    Voice::new(files.join("voice"), fetch(downloader), Box::new(move || waker.wake()))
}

/// How models that run on this computer are fetched.
pub(super) fn fetch(downloader: Downloader) -> sanderling_voice::Fetch {
    // It can go to other threads, but only one at a time may use it.
    let downloader = Mutex::new(downloader);
    Box::new(move |url, limit, progress| {
        let downloader = downloader.lock().unwrap_or_else(PoisonError::into_inner).clone();
        downloader.get_with_progress(Url::parse(url).ok()?, limit, progress)
    })
}

/// What the bar shows.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Shown {
    text: String,
    buttons: Vec<Cow<'static, str>>,
    /// Whether screen readers tell of it by themselves. They should not talk over the voice.
    pub is_news: bool,
}

/// None if there is nothing to show.
fn shown(state: &State) -> Option<Shown> {
    let speed = || Cow::Owned(speed_label(state.speed));
    let (text, buttons, is_news): (_, Vec<Cow<'static, str>>, _) = match &state.phase {
        Phase::Idle | Phase::Finished => return None,
        Phase::NeedsDownload { bytes } => {
            let size = bytes / 1_000_000;
            let text =
                format!("Listen Mode needs a voice ({size} MB). It runs on this computer.");
            (text, vec![DOWNLOAD.into(), NOT_NOW.into()], true)
        }
        Phase::Downloading { done, total } => {
            let percent = done * 100 / (*total).max(1);
            (format!("Getting the voice\u{2026} {percent} %"), vec![CANCEL.into()], false)
        }
        Phase::Preparing | Phase::Speaking => {
            ("Listen Mode".into(), vec![PAUSE.into(), speed(), STOP.into()], false)
        }
        Phase::Paused => {
            ("Listen Mode is paused".into(), vec![RESUME.into(), speed(), STOP.into()], false)
        }
        Phase::Failed(error) => (error.clone(), vec![OK.into()], true),
    };
    Some(Shown { text, buttons, is_news })
}

/// Who reads, by the name in `sanderling_voice::voices`.
pub(super) fn reader_of(settings: &Settings) -> &'static str {
    let chosen = settings.reading_voice.as_deref();
    let voice = voices().iter().find(|voice| Some(voice.id) == chosen);
    voice.unwrap_or(&voices()[0]).id
}

fn speed_label(speed: f32) -> String {
    format!("Speed {speed}\u{d7}")
}

/// The next of the speeds, and the first one if this is none of them.
fn next_speed(speed: f32) -> f32 {
    let index = SPEEDS.iter().position(|other| *other == speed);
    SPEEDS[index.map_or(0, |index| (index + 1) % SPEEDS.len())]
}

/// The paragraphs of a text, each on its lines in the page.
fn paragraphs(text: &str) -> Vec<String> {
    let lines = text.lines().map(|line| line.trim().to_owned());
    lines.filter(|line| !line.is_empty()).collect()
}

impl Browser {
    pub(super) fn read_aloud(&mut self, text: &str) {
        let Some(voice) = &self.shared.voice else {
            return;
        };
        let paragraphs = paragraphs(text);
        if !paragraphs.is_empty() {
            self.shared.read_by.set(Some(self.id));
            self.shared.book_read_by.set(None);
            self.choose_voice();
            voice.read(paragraphs, 0);
            self.update_reading_bar();
        }
    }

    /// Has the voice read as the settings say, also what it reads right now.
    pub(super) fn choose_voice(&self) {
        if let Some(voice) = &self.shared.voice {
            voice.set_speed(self.settings.reading_speed.unwrap_or(1.0));
            voice.set_voice(reader_of(&self.settings));
        }
    }

    /// Ends it if this window has started it.
    pub(super) fn stop_reading(&mut self) {
        if self.shared.read_by.get() == Some(self.id) {
            self.shared.read_by.set(None);
            if let Some(voice) = &self.shared.voice {
                voice.stop();
            }
        }
    }

    /// To the next of the speeds, and keeps it.
    pub(super) fn change_reading_speed(&mut self) {
        let Some(voice) = &self.shared.voice else {
            return;
        };
        let speed = next_speed(voice.state().speed);
        voice.set_speed(speed);
        self.settings.reading_speed = (speed != 1.0).then_some(speed);
        self.save_settings();
    }

    pub(super) fn update_reading_bar(&mut self) {
        let is_ours = self.shared.read_by.get() == Some(self.id);
        let voice = self.shared.voice.as_ref().filter(|_| is_ours);
        let wanted = voice.and_then(|voice| shown(&voice.state()));
        if wanted.is_none() {
            if is_ours {
                self.shared.read_by.set(None);
            }
            if self.reading_bar.take().is_some() {
                self.window.request_redraw();
            }
            return;
        }
        let is_lower = self.notice.is_some();
        match &mut self.reading_bar {
            Some((shown, _, was_lower)) if Some(&*shown) == wanted.as_ref() => {
                if *was_lower == is_lower {
                    return;
                }
                *was_lower = is_lower;
            }
            _ => {
                let Some(wanted) = wanted else { return };
                let (context, room) = (self.context.clone(), self.room());
                let fonts = &mut self.fonts;
                let buttons: Vec<&str> = wanted.buttons.iter().map(|button| &**button).collect();
                let bar = Notice::new(context, &wanted.text, &buttons, fonts, room);
                self.reading_bar = Some((wanted, bar, is_lower));
            }
        }
        self.arrange_reading_bar();
        self.window.request_redraw();
    }

    /// Below the other notice, if there is one.
    pub(super) fn arrange_reading_bar(&mut self) {
        let mut room = self.room();
        if let Some((_, bar, is_lower)) = &mut self.reading_bar {
            if *is_lower {
                room.top += (notice::HEIGHT + GAP) * room.scale;
            }
            bar.arrange(room);
        }
    }

    /// The bar, unless a film or the like has the whole screen.
    pub(super) fn shown_reading_bar(&self) -> Option<&(Shown, Notice, bool)> {
        self.reading_bar.as_ref().filter(|_| !self.tabs.is_fullscreen.get())
    }

    /// The mouse was pressed. Returns whether it was on the bar.
    pub(super) fn press_on_reading_bar(&mut self, button: MouseButton) -> bool {
        let Some((shown, bar, _)) = self.shown_reading_bar() else {
            return false;
        };
        if !bar.contains(self.cursor) {
            return false;
        }
        let pressed = match bar.click(self.cursor) {
            _ if button != MouseButton::Left => return true,
            Wish::Nothing => return true,
            Wish::Button(index) => shown.buttons[index].clone(),
            Wish::Close => STOP.into(),
        };
        if let Some(voice) = &self.shared.voice {
            match &*pressed {
                DOWNLOAD => voice.download(),
                PAUSE => voice.pause(),
                RESUME => voice.resume(),
                label if label == speed_label(voice.state().speed) => self.change_reading_speed(),
                _ => self.stop_reading(),
            }
        }
        self.update_reading_bar();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_happens() {
        let shown = |phase| shown(&State { phase, place: None, speed: 1.25, voice: "juniper" });
        assert_eq!(shown(Phase::Idle), None);
        assert_eq!(shown(Phase::Finished), None);
        let question = shown(Phase::NeedsDownload { bytes: 66_080_000 }).unwrap();
        assert!(question.text.contains("66 MB"));
        assert_eq!(question.buttons, [DOWNLOAD, NOT_NOW]);
        let getting = shown(Phase::Downloading { done: 33, total: 66 }).unwrap();
        assert!(getting.text.ends_with("50 %"));
        let speaking = shown(Phase::Speaking).unwrap();
        assert_eq!(speaking.buttons, [PAUSE, "Speed 1.25\u{d7}", STOP]);
        assert!(!speaking.is_news);
        assert_eq!(shown(Phase::Paused).unwrap().buttons, [RESUME, "Speed 1.25\u{d7}", STOP]);
    }

    #[test]
    fn goes_through_the_speeds() {
        let mut speed = 1.0;
        for _ in SPEEDS {
            speed = next_speed(speed);
        }
        assert_eq!(speed, 1.0);
        // Such as one that somebody has written into the settings.
        assert_eq!(next_speed(1.1), 1.0);
    }

    #[test]
    fn knows_who_reads() {
        let mut settings = Settings::default();
        assert_eq!(reader_of(&settings), "juniper");
        settings.reading_voice = Some("hugh".into());
        assert_eq!(reader_of(&settings), "hugh");
        // Such as one that a later version no longer has.
        settings.reading_voice = Some("nobody".into());
        assert_eq!(reader_of(&settings), "juniper");
    }

    #[test]
    fn splits_paragraphs() {
        assert_eq!(paragraphs(" One.\n\n \tTwo. \r\nThree"), ["One.", "Two.", "Three"]);
        assert!(paragraphs(" \n ").is_empty());
    }
}
