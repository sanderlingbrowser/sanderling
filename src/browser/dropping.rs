//! Files that the user drags over the window from another program. The page under the mouse can take
//! them, and otherwise they open in tabs.
//!
//! winit has none of this on Wayland, where files cannot be dropped at all.

use std::path::{Path, PathBuf};
use std::sync::PoisonError;
use std::time::{Duration, Instant};

use servo::{
    DevicePoint, FileDragAction, FileDragEvent, InputEvent, InputEventId, InputEventResult, WebView,
};

use super::{Browser, overlay};
use crate::on_screen;

/// How often the page hears where the files are. The system does not say when they move.
const EVERY: Duration = Duration::from_millis(50);

/// Files are let go of one by one, and this is how long to wait for the rest.
const REST: Duration = Duration::from_millis(100);

/// A page that says nothing for this long after a drop does not get the files.
const LONGEST_ANSWER: Duration = Duration::from_secs(10);

/// What came of an event that a page has got, see `Tabs::awaited_drag`.
pub type DragAnswer = (InputEventId, InputEventResult);

#[derive(Default)]
pub(super) struct Dropping {
    /// The files over the window.
    hovering: Vec<PathBuf>,
    /// The page that has heard of them.
    page: Option<WebView>,
    /// When to look again where the mouse is.
    next: Option<Instant>,
    /// The files that the user has let go of.
    dropped: Vec<PathBuf>,
    /// When the last of them came.
    dropped_at: Option<Instant>,
    /// The page that has them now and has not answered, and since when.
    asked: Option<(WebView, Instant)>,
}

impl Browser {
    pub(super) fn files_hover(&mut self, path: PathBuf) {
        if self.dropping.dropped.is_empty() {
            self.dropping.hovering.push(path);
            // They come one by one, and the page is to hear of all of them at once.
            self.dropping.next.get_or_insert_with(|| Instant::now() + EVERY);
        }
    }

    pub(super) fn files_left(&mut self) {
        self.dropping.hovering.clear();
        self.dropping.next = None;
        self.leave_page_with_files();
    }

    pub(super) fn file_dropped(&mut self, path: PathBuf) {
        self.dropping.dropped.push(path);
        self.dropping.dropped_at = Some(Instant::now());
    }

    fn leave_page_with_files(&mut self) {
        self.tabs.awaited_drag.set(None);
        if let Some(page) = self.dropping.page.take() {
            page.notify_input_event(InputEvent::FileDrag(FileDragEvent {
                action: FileDragAction::Leave,
                point: None,
                screen_point: None,
                types: Vec::new(),
            }));
        }
    }

    /// The page under the mouse, if nothing of the browser's own is above it.
    fn page_for_files(&mut self) -> Option<(WebView, DevicePoint)> {
        let mouse = on_screen::mouse(&self.window)?;
        let size = self.window.inner_size();
        let right = size.width.saturating_sub(self.tabs.panel_width());
        let right = right.saturating_sub(self.tabs.devtools_width());
        let point = self.tabs.on_page(mouse);
        let is_on_page = point.x >= 0.0
            && point.y >= 0.0
            && mouse.x < right as f32
            && mouse.y < size.height as f32;
        let is_covered = overlay(&mut self.overlays, &self.tabs).is_some()
            || self.popup.is_some()
            || self.import.is_some()
            || self.printing.is_some()
            || self.shown_password_window().is_some()
            || self.shown_passkey_window().is_some();
        let page = self.tabs.page().filter(|_| is_on_page && !is_covered)?;
        Some((page, point))
    }

    /// Does what is due. Returns when to come again.
    pub(super) fn tick_dropping(&mut self) -> Option<Instant> {
        if let Some(next) = self.tick_asked() {
            return Some(next);
        }
        if let Some(at) = self.dropping.dropped_at {
            let is_all = self.dropping.dropped.len() >= self.dropping.hovering.len()
                && !self.dropping.hovering.is_empty();
            if !is_all && at.elapsed() < REST {
                return Some(at + REST);
            }
            self.let_go();
            return self.tick_asked();
        }
        let next = self.dropping.next?;
        let now = Instant::now();
        if next > now {
            return Some(next);
        }
        // A busy page would otherwise have to catch up with all the places.
        let is_waiting =
            self.tabs.awaited_drag.get().is_some() && self.tabs.drag_answer.take().is_none();
        if !is_waiting {
            self.hover_page();
        }
        let next = now + EVERY;
        self.dropping.next = Some(next);
        Some(next)
    }

    fn hover_page(&mut self) {
        let under = self.page_for_files();
        let is_other = match (&self.dropping.page, &under) {
            (Some(before), Some((page, _))) => before.id() != page.id(),
            (Some(_), None) => true,
            (None, _) => false,
        };
        if is_other {
            self.leave_page_with_files();
        }
        if let Some((page, point)) = under {
            let on_screen =
                on_screen::mouse(&self.window).and_then(|at| on_screen::point(&self.window, at));
            let id = page.notify_input_event(InputEvent::FileDrag(FileDragEvent {
                action: FileDragAction::Over,
                point: Some(point.into()),
                screen_point: on_screen,
                types: types(&self.dropping.hovering),
            }));
            self.tabs.awaited_drag.set(Some(id));
            self.dropping.page = Some(page);
        }
    }

    /// The user has let go of the files.
    fn let_go(&mut self) {
        let files = std::mem::take(&mut self.dropping.dropped);
        self.dropping.dropped_at = None;
        self.dropping.hovering.clear();
        self.dropping.next = None;
        let Some((page, point)) = self.page_for_files() else {
            self.leave_page_with_files();
            return self.open_files(files);
        };
        self.dropping.page = None;
        self.tabs.drag_answer.set(None);
        // What pages do after a click, they may also do after this.
        self.tabs.note_action();
        let on_screen =
            on_screen::mouse(&self.window).and_then(|at| on_screen::point(&self.window, at));
        let types = types(&files);
        let id = page.drop_files(files, point.into(), on_screen, types);
        self.tabs.awaited_drag.set(Some(id));
        self.dropping.asked = Some((page, Instant::now()));
    }

    /// Opens the files if the page that they were dropped on does not want them. Returns when to
    /// come again while that is not known.
    fn tick_asked(&mut self) -> Option<Instant> {
        let (page, since) = self.dropping.asked.as_ref()?;
        let is_taken = match self.tabs.drag_answer.take() {
            Some((_, result)) => result.contains(InputEventResult::Consumed),
            None if since.elapsed() < LONGEST_ANSWER && self.tabs.has(page.id()) => {
                return Some(*since + LONGEST_ANSWER);
            }
            None => false,
        };
        let files = match is_taken {
            true => Vec::new(),
            false => page.take_dropped_files(),
        };
        self.tabs.awaited_drag.set(None);
        self.dropping.asked = None;
        self.open_files(files);
        None
    }

    fn open_files(&mut self, files: Vec<PathBuf>) {
        let mut chosen = (self.chosen_files.lock()).unwrap_or_else(PoisonError::into_inner);
        chosen.extend(files);
        drop(chosen);
        self.open_chosen_files();
    }
}

/// The kinds of files that a page may know before it has them. Folders have none.
fn types(files: &[PathBuf]) -> Vec<String> {
    let type_of = |path: &PathBuf| match is_folder(path) {
        true => String::new(),
        false => mime_guess::from_path(path)
            .first()
            .map_or_else(String::new, |kind| kind.essence_str().to_owned()),
    };
    files.iter().map(type_of).collect()
}

fn is_folder(path: &Path) -> bool {
    // Only a look at the name, because files can be on slow drives in the network.
    path.extension().is_none() && path.is_dir()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        let files = ["/a/b.PNG", "/a/c.txt", "/a/d.unheard-of"].map(PathBuf::from);
        assert_eq!(types(&files), ["image/png", "text/plain", ""]);
        assert_eq!(types(&[std::env::temp_dir()]), [""]);
    }
}
