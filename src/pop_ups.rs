//! Decides which windows a page may open by itself. A click or a key on the page is good for one,
//! for a few seconds. Everything else is most likely advertising.
//!
//! This counts what the browser itself has sent to the page. What the page's process says is only
//! ever a reason to refuse, because the process may be under the control of an attacker.

use std::time::{Duration, Instant};

use servo::{InputEvent, InputEventId, Key, KeyState, MouseButtonAction, NamedKey};
use url::Url;

/// How long after a click or a key a page can open a window, as in other browsers.
const LIMIT: Duration = Duration::from_secs(5);

/// What the user has last done on a page.
pub struct Gate<Id = InputEventId> {
    input: Option<Input<Id>>,
}

struct Input<Id> {
    /// None if it was not an event, but an agent that has done something with a script.
    id: Option<Id>,
    /// When the page was done with it. Until then it can take as long as it wants, such as while it
    /// asks something with `confirm()`.
    handled_at: Option<Instant>,
    /// The link under the mouse, until it has opened.
    link: Option<Url>,
    is_used: bool,
}

impl<Id> Input<Id> {
    fn is_over(&self) -> bool {
        self.handled_at.is_some_and(|at| at.elapsed() >= LIMIT)
    }
}

impl<Id> Default for Gate<Id> {
    fn default() -> Self {
        Self { input: None }
    }
}

impl<Id: PartialEq> Gate<Id> {
    /// The page was sent a press of a mouse button or a key.
    pub fn pressed(&mut self, id: Id, link: Option<Url>) {
        self.input = Some(Input {
            id: Some(id),
            handled_at: None,
            link,
            is_used: false,
        });
    }

    /// The page was sent the end of that. Most open windows only now, but nobody gets a second one
    /// for it.
    pub fn released(&mut self, id: Id) {
        if let Some(input) = &mut self.input
            && !input.is_over()
        {
            input.id = Some(id);
            input.handled_at = None;
        }
    }

    /// An agent has done something with the page that is no event.
    pub fn acted(&mut self) {
        self.input = Some(Input {
            id: None,
            handled_at: Some(Instant::now()),
            link: None,
            is_used: false,
        });
    }

    /// The page is done with an event.
    pub fn handled(&mut self, id: Id) {
        if let Some(input) = &mut self.input
            && input.id == Some(id)
        {
            input.handled_at = Some(Instant::now());
        }
    }

    /// Another page has taken the place of the one that was used.
    pub fn clear(&mut self) {
        self.input = None;
    }

    /// Whether the page may open a window now. `has_activation` is what the page's process says.
    pub fn opens(&mut self, url: Option<&Url>, has_activation: bool) -> bool {
        let Some(input) = &mut self.input else {
            return false;
        };
        if input.is_over() {
            return false;
        }
        // The user wants to go there, also if a script was faster with something else.
        if url.is_some() && input.link.as_ref() == url {
            input.link = None;
            input.is_used = true;
            return true;
        }
        if input.is_used || !(has_activation || input.id.is_none()) {
            return false;
        }
        input.is_used = true;
        true
    }
}

/// Whether an event is the press of a mouse button or a key, or the end of it. None for others, and
/// for what does not count: Esc is for getting away from something, a held key is one key, and Ctrl
/// and the like are often for the browser.
pub fn is_press(event: &InputEvent) -> Option<bool> {
    match event {
        InputEvent::MouseButton(event) => Some(event.action == MouseButtonAction::Down),
        InputEvent::Keyboard(event)
            if !event.event.repeat
                && !matches!(
                    event.event.key,
                    Key::Named(
                        NamedKey::Escape
                            | NamedKey::Control
                            | NamedKey::Shift
                            | NamedKey::Alt
                            | NamedKey::AltGraph
                            | NamedKey::Meta
                    )
                ) =>
        {
            Some(event.event.state == KeyState::Down)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    #[test]
    fn a_click_is_good_for_one_window() {
        let ad = url("https://ads.example/");
        let mut gate = Gate::<u32>::default();
        assert!(!gate.opens(Some(&ad), true));
        gate.pressed(1, None);
        gate.handled(1);
        gate.released(2);
        assert!(!gate.opens(Some(&ad), false), "in another frame");
        assert!(gate.opens(Some(&ad), true));
        assert!(!gate.opens(Some(&ad), true));
        // The end of the same click is not another one.
        gate.handled(2);
        gate.released(3);
        assert!(!gate.opens(None, true));
        gate.pressed(4, None);
        assert!(gate.opens(None, true));
        gate.pressed(5, None);
        gate.clear();
        assert!(!gate.opens(None, true));
    }

    #[test]
    fn a_link_opens_after_a_pop_up() {
        let (ad, link) = (url("https://ads.example/"), url("https://news.example/"));
        let mut gate = Gate::<u32>::default();
        gate.pressed(1, Some(link.clone()));
        assert!(gate.opens(Some(&ad), true));
        assert!(gate.opens(Some(&link), false));
        assert!(!gate.opens(Some(&link), true));
        gate.pressed(2, Some(link.clone()));
        assert!(gate.opens(Some(&link), true));
        assert!(!gate.opens(Some(&ad), true));
    }

    #[test]
    fn a_click_does_not_count_for_ever() {
        let mut gate = Gate::<u32>::default();
        gate.pressed(1, None);
        gate.handled(1);
        let Some(long_ago) = Instant::now().checked_sub(LIMIT) else {
            return;
        };
        gate.input.as_mut().unwrap().handled_at = Some(long_ago);
        // Such as the end of the keys that have brought the user back to this tab.
        gate.released(2);
        assert!(!gate.opens(None, true));
        // A page that is still busy with it has not had its chance yet.
        gate.input.as_mut().unwrap().handled_at = None;
        assert!(gate.opens(None, true));
    }
}
