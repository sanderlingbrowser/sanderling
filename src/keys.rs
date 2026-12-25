//! Hands the window's events to Servo in its own terms.

use std::borrow::Cow;

use servo::{
    Code, CompositionEvent, CompositionState, Cursor, ImeEvent, Key, KeyState, KeyboardEvent,
    Location, Modifiers, NamedKey,
};
use winit::event::{ElementState, Ime, KeyEvent, MouseButton};
use winit::keyboard::{Key as WindowKey, KeyLocation, ModifiersState, PhysicalKey};
use winit::window::CursorIcon;

/// The key that shortcuts of programs start with.
pub const COMMAND: ModifiersState = if cfg!(target_os = "macos") {
    ModifiersState::SUPER
} else {
    ModifiersState::CONTROL
};

/// A label with a shortcut in it, as in "New tab (Ctrl+T)", with the name of this system's key.
pub fn label(text: &str) -> Cow<'_, str> {
    if cfg!(target_os = "macos") {
        text.replace("(Ctrl+", "(Cmd+").into()
    } else {
        text.into()
    }
}

/// Whether [`COMMAND`] is held, maybe with others.
pub fn has_command(modifiers: ModifiersState) -> bool {
    modifiers.contains(COMMAND)
}

/// Whether a letter key types its letter while these are held.
pub fn types_letters(modifiers: ModifiersState) -> bool {
    if cfg!(target_os = "macos") {
        // Option types special characters.
        !modifiers.intersects(ModifiersState::SUPER | ModifiersState::CONTROL)
    } else {
        // AltGr counts as both.
        !modifiers.control_key() || modifiers.alt_key()
    }
}

pub fn keyboard_event(event: &KeyEvent, modifiers: ModifiersState) -> KeyboardEvent {
    KeyboardEvent::new_without_event(
        match event.state {
            ElementState::Pressed => KeyState::Down,
            ElementState::Released => KeyState::Up,
        },
        key(&event.logical_key),
        code(event.physical_key),
        match event.location {
            KeyLocation::Standard => Location::Standard,
            KeyLocation::Left => Location::Left,
            KeyLocation::Right => Location::Right,
            KeyLocation::Numpad => Location::Numpad,
        },
        self::modifiers(modifiers),
        event.repeat,
        false,
    )
}

pub fn modifiers(modifiers: ModifiersState) -> Modifiers {
    let mut result = Modifiers::empty();
    result.set(Modifiers::SHIFT, modifiers.shift_key());
    result.set(Modifiers::CONTROL, modifiers.control_key());
    result.set(Modifiers::ALT, modifiers.alt_key());
    result.set(Modifiers::META, modifiers.super_key());
    result
}

/// Both sides name their keys after the same web standard, except for a few.
fn key(key: &WindowKey) -> Key {
    match key {
        WindowKey::Character(text) => Key::Character(text.to_string()),
        WindowKey::Named(key) => match format!("{key:?}").as_str() {
            "Space" => Key::Character(" ".into()),
            "Super" => Key::Named(NamedKey::Meta),
            name => Key::Named(name.parse().unwrap_or(NamedKey::Unidentified)),
        },
        WindowKey::Dead(_) => Key::Named(NamedKey::Dead),
        WindowKey::Unidentified(_) => Key::Named(NamedKey::Unidentified),
    }
}

fn code(key: PhysicalKey) -> Code {
    let PhysicalKey::Code(code) = key else {
        return Code::Unidentified;
    };
    match format!("{code:?}").as_str() {
        "SuperLeft" => Code::MetaLeft,
        "SuperRight" => Code::MetaRight,
        name => name.parse().unwrap_or(Code::Unidentified),
    }
}

/// What an input method does, for a page. `is_composing` is kept from one event to the next.
pub fn ime_events(event: Ime, is_composing: &mut bool) -> Vec<ImeEvent> {
    let composition = |state, data| ImeEvent::Composition(CompositionEvent { state, data });
    let was_composing = *is_composing;
    match event {
        // This is about the input method being there, not about its use. Servo's `Dismissed` would
        // take the focus away from the text box.
        Ime::Enabled => Vec::new(),
        Ime::Preedit(text, _) if text.is_empty() && !was_composing => Vec::new(),
        Ime::Preedit(text, _) => {
            *is_composing = true;
            let start = (!was_composing).then(|| composition(CompositionState::Start, "".into()));
            let update = composition(CompositionState::Update, text);
            start.into_iter().chain([update]).collect()
        }
        Ime::Commit(text) if was_composing => {
            *is_composing = false;
            vec![composition(CompositionState::End, text)]
        }
        Ime::Commit(text) => vec![ImeEvent::Commit(text)],
        Ime::Disabled if was_composing => {
            *is_composing = false;
            vec![composition(CompositionState::End, String::new())]
        }
        Ime::Disabled => Vec::new(),
    }
}

pub fn mouse_button(button: MouseButton) -> servo::MouseButton {
    match button {
        MouseButton::Left => servo::MouseButton::Primary,
        MouseButton::Right => servo::MouseButton::Secondary,
        MouseButton::Middle => servo::MouseButton::Auxiliary,
        MouseButton::Back => servo::MouseButton::Back,
        MouseButton::Forward => servo::MouseButton::Forward,
        MouseButton::Other(number) => servo::MouseButton::Other(number),
    }
}

/// The mouse pointer to show. None hides it.
pub fn cursor(cursor: Cursor) -> Option<CursorIcon> {
    if cursor == Cursor::None {
        return None;
    }
    // Both are named after the CSS values: `NotAllowed` is `not-allowed`.
    let mut name = String::new();
    for letter in format!("{cursor:?}").chars() {
        if letter.is_uppercase() && !name.is_empty() {
            name.push('-');
        }
        name.push(letter.to_ascii_lowercase());
    }
    Some(name.parse().unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use winit::keyboard::{KeyCode, NamedKey as WindowNamedKey};

    use super::*;

    #[test]
    fn keys() {
        let named = |name| key(&WindowKey::Named(name));
        assert_eq!(named(WindowNamedKey::Enter), Key::Named(NamedKey::Enter));
        assert_eq!(
            named(WindowNamedKey::ArrowLeft),
            Key::Named(NamedKey::ArrowLeft)
        );
        assert_eq!(named(WindowNamedKey::F5), Key::Named(NamedKey::F5));
        assert_eq!(named(WindowNamedKey::Space), Key::Character(" ".into()));
        assert_eq!(code(PhysicalKey::Code(KeyCode::KeyA)), Code::KeyA);
        assert_eq!(
            code(PhysicalKey::Code(KeyCode::NumpadEnter)),
            Code::NumpadEnter
        );
        assert_eq!(code(PhysicalKey::Code(KeyCode::SuperLeft)), Code::MetaLeft);
    }

    #[test]
    fn cursors() {
        assert_eq!(cursor(Cursor::None), None);
        for (from, to) in [
            (Cursor::Default, CursorIcon::Default),
            (Cursor::Pointer, CursorIcon::Pointer),
            (Cursor::Text, CursorIcon::Text),
            (Cursor::NotAllowed, CursorIcon::NotAllowed),
            (Cursor::EResize, CursorIcon::EResize),
            (Cursor::NeswResize, CursorIcon::NeswResize),
            (Cursor::ColResize, CursorIcon::ColResize),
            (Cursor::AllScroll, CursorIcon::AllScroll),
        ] {
            assert_eq!(cursor(from), Some(to));
        }
    }
}
