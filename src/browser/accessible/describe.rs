//! A line about a node, for `:a11y` in the developer tools and for tests.

use std::fmt::Write;

use servo::accesskit::{Invalid, Live, Node, Role, Toggled};

const LONGEST: usize = 200;

/// The names of ARIA where there is one, because that is what pages are written with.
fn name(role: Role) -> String {
    let name = match role {
        Role::Label => "text",
        Role::RootWebArea | Role::Document => "document",
        Role::GenericContainer => "generic",
        Role::MultilineTextInput
        | Role::TextInput
        | Role::PasswordInput
        | Role::EmailInput
        | Role::UrlInput
        | Role::PhoneNumberInput
        | Role::DateInput
        | Role::DateTimeInput
        | Role::MonthInput
        | Role::TimeInput
        | Role::WeekInput => "textbox",
        Role::SearchInput => "searchbox",
        Role::EditableComboBox => "combobox",
        Role::RadioButton => "radio",
        Role::ListBoxOption => "option",
        Role::Image => "img",
        Role::ProgressIndicator => "progressbar",
        Role::DisclosureTriangle => "button",
        Role::Splitter => "separator",
        role => {
            // `ColumnHeader` is `columnheader` there.
            return format!("{role:?}").to_lowercase();
        }
    };
    name.into()
}

fn quoted(text: &str) -> String {
    let text = match text.char_indices().nth(LONGEST) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    };
    format!("{text:?}")
}

pub fn add(node: &Node, has_focus: bool, line: &mut String) {
    // Writing to a string does not fail.
    let _ = write_line(node, has_focus, line);
}

fn write_line(node: &Node, has_focus: bool, line: &mut String) -> std::fmt::Result {
    line.push_str(&name(node.role()));
    if let Some(label) = node.label() {
        write!(line, " {}", quoted(label))?;
    }
    if let Some(value) = node.value() {
        match node.role() {
            Role::Label => write!(line, " {}", quoted(value))?,
            _ => write!(line, " value={}", quoted(value))?,
        }
    } else if let Some(value) = node.numeric_value() {
        write!(line, " value={value}")?;
    }
    if let Some(description) = node.description() {
        write!(line, " description={}", quoted(description))?;
    }
    if let Some(placeholder) = node.placeholder() {
        write!(line, " placeholder={}", quoted(placeholder))?;
    }
    if let Some(level) = node.level() {
        write!(line, " level={}", level.saturating_add(1))?;
    }
    match node.toggled() {
        // As in `aria-pressed`.
        Some(Toggled::True) if node.role() == Role::Button => line.push_str(" pressed"),
        Some(Toggled::False) if node.role() == Role::Button => line.push_str(" not pressed"),
        Some(Toggled::True) => line.push_str(" checked"),
        Some(Toggled::False) => line.push_str(" unchecked"),
        Some(Toggled::Mixed) => line.push_str(" mixed"),
        None => {}
    }
    match node.is_expanded() {
        Some(true) => line.push_str(" expanded"),
        Some(false) => line.push_str(" collapsed"),
        None => {}
    }
    match node.is_selected() {
        Some(true) => line.push_str(" selected"),
        Some(false) | None => {}
    }
    for (is_so, word) in [
        (node.is_disabled(), "disabled"),
        (node.is_required(), "required"),
        (node.is_read_only(), "readonly"),
        (node.is_modal(), "modal"),
        (node.is_busy(), "busy"),
        (
            node.invalid()
                .is_some_and(|invalid| invalid == Invalid::True),
            "invalid",
        ),
        (node.aria_current().is_some(), "current"),
        (node.live() == Some(Live::Polite), "live"),
        (node.live() == Some(Live::Assertive), "live=assertive"),
        (has_focus, "focused"),
    ] {
        if is_so {
            write!(line, " {word}")?;
        }
    }
    if let (Some(row), Some(column)) = (node.row_index(), node.column_index()) {
        write!(line, " row={} column={}", row + 1, column + 1)?;
    }
    if let (Some(rows), Some(columns)) = (node.row_count(), node.column_count()) {
        write!(line, " rows={rows} columns={columns}")?;
    }
    if let (Some(place), Some(size)) = (node.position_in_set(), node.size_of_set()) {
        write!(line, " {} of {size}", place + 1)?;
    }
    Ok(())
}
