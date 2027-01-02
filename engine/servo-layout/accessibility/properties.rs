/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Added for Sanderling: what an element is and which state it is in, by its attributes and by what
//! the user has done with it. Roles are those of <https://w3c.github.io/html-aam/>.

use accesskit::{
    Action, AriaCurrent, HasPopup, Invalid, Live, Node, Orientation, Role, SortDirection,
    TextPosition, TextSelection, Toggled,
};
use layout_api::{ARIA_ROLE_TO_ACCESSKIT_ROLE, LayoutElement, LayoutNode};
use script::layout_dom::{ServoLayoutElement, ServoLayoutNode};
use style::Atom;
use style::dom::NodeInfo;
use stylo_dom::ElementState;
use web_atoms::{LocalName, local_name, ns};

/// What the name of a node is made of, apart from what is in it. See `names.rs`.
#[derive(Debug, Default, PartialEq)]
pub(super) struct NameParts {
    pub id: Option<String>,
    /// The shadow tree that the ids belong to.
    pub scope: usize,
    pub labelled_by: Vec<String>,
    pub described_by: Vec<String>,
    pub aria_label: Option<String>,
    pub aria_description: Option<String>,
    /// From an attribute that belongs to the element, such as `alt`.
    pub own: Option<String>,
    pub title: Option<String>,
    pub placeholder: Option<String>,
    /// For a `<label>`: the id of its field, if it names one.
    pub label_for: Option<Option<String>>,
    /// Whether a `<label>` can be for this.
    pub is_labelable: bool,
    /// What the focus is on while this has it, such as an entry of a list.
    pub active_descendant: Option<String>,
    /// What this counts as within another name, for a form field.
    pub value: Option<String>,
    /// The row and the column of a cell, if the page says them.
    pub place: (Option<usize>, Option<usize>),
    /// The same for how many rows and columns a table has.
    pub sizes: (Option<usize>, Option<usize>),
    /// Whether the page says which item of how many this is.
    pub has_own_place: bool,
    /// An element that is a line of its own keeps the words before and after it apart.
    pub is_block: bool,
}

pub(super) struct Properties {
    pub node: Node,
    pub names: NameParts,
    /// Whether assistive technology is not to know about it, or about what is in it.
    pub is_hidden: bool,
}

struct Attributes<'a, 'dom>(&'a ServoLayoutElement<'dom>);

impl Attributes<'_, '_> {
    fn get(&self, name: &str) -> Option<&str> {
        let name = LocalName::from(name);
        self.0
            .attribute_as_str(&ns!(), &name)
            .or_else(|| self.0.aria_default(&name))
    }

    fn has(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    /// None if it is not there, or only blank.
    fn text(&self, name: &str) -> Option<String> {
        let text = self.get(name)?.trim();
        (!text.is_empty()).then(|| text.to_owned())
    }

    fn number(&self, name: &str) -> Option<f64> {
        let number: f64 = self.get(name)?.trim().parse().ok()?;
        number.is_finite().then_some(number)
    }

    fn count(&self, name: &str) -> Option<usize> {
        self.get(name)?.trim().parse().ok()
    }

    /// None if it is neither true nor false.
    fn flag(&self, name: &str) -> Option<bool> {
        match self.get(name)?.trim() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        }
    }

    fn ids(&self, name: &str) -> Vec<String> {
        let ids = self.get(name).unwrap_or_default().split_ascii_whitespace();
        let ids: Vec<String> = ids.map(str::to_owned).collect();
        if ids.is_empty() {
            return self.0.given_aria_ids(&LocalName::from(name));
        }
        ids
    }
}

/// The first role of the attribute that there is. <https://w3c.github.io/aria/#host_general_role>
fn role_of_attribute(attributes: &Attributes<'_, '_>) -> Option<(Role, String)> {
    let all = attributes.get("role")?.split_ascii_whitespace();
    all.map(str::to_ascii_lowercase).find_map(|name| {
        let role = ARIA_ROLE_TO_ACCESSKIT_ROLE.get(&Atom::from(&*name))?;
        Some((*role, name))
    })
}

fn input_type(attributes: &Attributes<'_, '_>) -> String {
    attributes
        .get("type")
        .unwrap_or("text")
        .to_ascii_lowercase()
}

fn role_of_input(kind: &str, has_list: bool) -> Role {
    match kind {
        "button" | "submit" | "reset" | "image" | "file" => Role::Button,
        "checkbox" => Role::CheckBox,
        "radio" => Role::RadioButton,
        "range" => Role::Slider,
        "color" => Role::ColorWell,
        "date" => Role::DateInput,
        "datetime-local" => Role::DateTimeInput,
        "month" => Role::MonthInput,
        "week" => Role::WeekInput,
        "time" => Role::TimeInput,
        "number" => Role::SpinButton,
        "password" => Role::PasswordInput,
        "hidden" => Role::GenericContainer,
        _ if has_list => Role::EditableComboBox,
        "email" => Role::EmailInput,
        "search" => Role::SearchInput,
        "tel" => Role::PhoneNumberInput,
        "url" => Role::UrlInput,
        _ => Role::TextInput,
    }
}

/// Whether one of these elements is around it, before one that parts the page.
#[expect(unsafe_code)]
fn is_within(element: &ServoLayoutElement<'_>, names: &[LocalName], end: &[LocalName]) -> bool {
    // This only reads the names of ancestors, and nothing is changed meanwhile.
    let mut parent = unsafe { element.as_node().dangerous_dom_parent() };
    while let Some(node) = parent {
        if let Some(element) = node.as_element() {
            if names.contains(element.local_name()) {
                return true;
            }
            if end.contains(element.local_name()) {
                return false;
            }
        }
        parent = unsafe { node.dangerous_dom_parent() };
    }
    false
}

fn role_of_cell(element: &ServoLayoutElement<'_>, attributes: &Attributes<'_, '_>) -> Role {
    let is_in_head = || is_within(element, &[local_name!("thead")], &[local_name!("table")]);
    match attributes.get("scope").map(str::to_ascii_lowercase).as_deref() {
        Some("row" | "rowgroup") => Role::RowHeader,
        Some("col" | "colgroup") => Role::ColumnHeader,
        _ if is_in_head() => Role::ColumnHeader,
        // The first cell of a row that has other ones is about that row.
        _ => {
            #[expect(unsafe_code)]
            let row = unsafe { element.as_node().dangerous_dom_parent() };
            let has_data = row.is_some_and(|row| {
                row.dom_children().any(|cell| {
                    cell.as_element()
                        .is_some_and(|cell| cell.local_name() == &local_name!("td"))
                })
            });
            if has_data { Role::RowHeader } else { Role::ColumnHeader }
        },
    }
}

fn role_of_element(
    element: &ServoLayoutElement<'_>,
    attributes: &Attributes<'_, '_>,
    has_name: bool,
) -> Role {
    // A header or a footer is that of the page only outside of these.
    let is_in_part = || {
        let parts = [
            local_name!("article"),
            local_name!("aside"),
            local_name!("main"),
            local_name!("nav"),
            local_name!("section"),
        ];
        is_within(element, &parts, &[])
    };
    match &**element.local_name() {
        "a" | "area" if attributes.has("href") => Role::Link,
        "address" | "optgroup" | "fieldset" | "hgroup" => Role::Group,
        "article" => Role::Article,
        "aside" => Role::Complementary,
        "abbr" => Role::Abbr,
        "audio" => Role::Audio,
        "blockquote" => Role::Blockquote,
        "body" => Role::RootWebArea,
        "br" | "wbr" => Role::GenericContainer,
        "button" => Role::Button,
        "canvas" => Role::Canvas,
        "caption" => Role::Caption,
        "code" => Role::Code,
        "dd" => Role::Definition,
        "del" | "s" => Role::ContentDeletion,
        "details" => Role::Details,
        "dfn" | "dt" => Role::Term,
        "dialog" => Role::Dialog,
        "dl" => Role::DescriptionList,
        "em" => Role::Emphasis,
        "embed" | "object" => Role::EmbeddedObject,
        "figcaption" => Role::FigureCaption,
        "figure" => Role::Figure,
        "footer" if is_in_part() => Role::SectionFooter,
        "footer" => Role::ContentInfo,
        "form" if has_name => Role::Form,
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => Role::Heading,
        "header" if is_in_part() => Role::SectionHeader,
        "header" => Role::Banner,
        "hr" => Role::Splitter,
        "iframe" | "frame" => Role::Iframe,
        // A picture with an empty name is there to look nice.
        "img" if attributes.get("alt") == Some("") && !has_name => Role::GenericContainer,
        "img" => Role::Image,
        "input" => role_of_input(&input_type(attributes), attributes.has("list")),
        "ins" => Role::ContentInsertion,
        "legend" => Role::Legend,
        "li" => Role::ListItem,
        "main" => Role::Main,
        "mark" => Role::Mark,
        "math" => Role::Math,
        "menu" | "ol" | "ul" => Role::List,
        "meter" => Role::Meter,
        "nav" => Role::Navigation,
        "option" => Role::ListBoxOption,
        "output" => Role::Status,
        "p" => Role::Paragraph,
        "progress" => Role::ProgressIndicator,
        "search" => Role::Search,
        "section" if has_name => Role::Region,
        "select" if is_list(attributes) => Role::ListBox,
        "select" => Role::ComboBox,
        "strong" => Role::Strong,
        // The button of a `<details>`.
        "summary" => Role::DisclosureTriangle,
        "svg" if has_name => Role::Image,
        "table" => Role::Table,
        "tbody" | "tfoot" | "thead" => Role::RowGroup,
        "td" => Role::Cell,
        "textarea" => Role::MultilineTextInput,
        "th" => role_of_cell(element, attributes),
        "time" => Role::Time,
        "tr" => Role::Row,
        "video" => Role::Video,
        _ => Role::GenericContainer,
    }
}

fn is_list(attributes: &Attributes<'_, '_>) -> bool {
    attributes.has("multiple") || attributes.count("size").is_some_and(|size| size > 1)
}

/// The text of the options that are chosen.
fn chosen_options(node: ServoLayoutNode<'_>, texts: &mut Vec<String>, first: &mut Option<String>) {
    for child in node.dom_children() {
        let Some(element) = child.as_element() else {
            continue;
        };
        if element.local_name() != &local_name!("option") {
            chosen_options(child, texts, first);
            continue;
        }
        let label = Attributes(&element).text("label");
        let text = || label.clone().unwrap_or_else(|| text_within(child));
        if element
            .accessibility_facts()
            .state
            .contains(ElementState::CHECKED)
        {
            texts.push(text());
        } else if first.is_none() {
            *first = Some(text());
        }
    }
}

fn text_within(node: ServoLayoutNode<'_>) -> String {
    fn collect(node: ServoLayoutNode<'_>, text: &mut String) {
        for child in node.dom_children() {
            if child.is_text_node() {
                text.push_str(&child.text_content());
            } else {
                collect(child, text);
            }
        }
    }
    let mut text = String::new();
    collect(node, &mut text);
    one_line(&text)
}

/// With one blank wherever there are several, or a new line.
pub(super) fn one_line(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    words.join(" ")
}

/// Whether the keyboard or a click can get to it. The page itself decides that with much more in
/// view; this is what it says to begin with.
fn is_focusable(name: &str, attributes: &Attributes<'_, '_>, is_disabled: bool) -> bool {
    match name {
        "button" | "input" | "select" | "textarea" => {
            !is_disabled && !(name == "input" && input_type(attributes) == "hidden")
        },
        _ if attributes.number("tabindex").is_some() => true,
        "a" | "area" => attributes.has("href"),
        "audio" | "video" => attributes.has("controls"),
        "summary" | "iframe" => true,
        _ => is_editable(attributes),
    }
}

fn is_editable(attributes: &Attributes<'_, '_>) -> bool {
    attributes
        .get("contenteditable")
        .is_some_and(|value| !value.eq_ignore_ascii_case("false"))
}

pub(super) fn is_field(role: Role) -> bool {
    matches!(
        role,
        Role::TextInput |
            Role::MultilineTextInput |
            Role::SearchInput |
            Role::DateInput |
            Role::DateTimeInput |
            Role::WeekInput |
            Role::MonthInput |
            Role::TimeInput |
            Role::EmailInput |
            Role::PasswordInput |
            Role::PhoneNumberInput |
            Role::UrlInput |
            Role::SpinButton |
            Role::EditableComboBox
    )
}

fn is_pressed_to_use(role: Role) -> bool {
    matches!(
        role,
        Role::Button |
            Role::CheckBox |
            Role::ColorWell |
            Role::ComboBox |
            Role::DisclosureTriangle |
            Role::Link |
            Role::ListBoxOption |
            Role::MenuItem |
            Role::MenuItemCheckBox |
            Role::MenuItemRadio |
            Role::RadioButton |
            Role::Switch |
            Role::Tab |
            Role::TreeItem
    )
}

/// Everything about an element that does not depend on others, on its place or on what is in it.
pub(super) fn properties(element: &ServoLayoutElement<'_>) -> Properties {
    let facts = element.accessibility_facts();
    let attributes = Attributes(element);
    let name = element.local_name().to_ascii_lowercase();
    // SVG has some elements with the same names, which are something else.
    let name = match &*name {
        "svg" | "a" => &*name,
        "image" if !facts.is_html => "img",
        _ if !facts.is_html => "",
        name => name,
    };
    let labelled_by = attributes.ids("aria-labelledby");
    let aria_label = attributes.text("aria-label");
    let title = attributes.text("title");
    let has_name = aria_label.is_some() || !labelled_by.is_empty() || title.is_some();
    let is_disabled = facts.state.contains(ElementState::DISABLED);
    let is_focusable = is_focusable(name, &attributes, is_disabled);

    let own_role = role_of_element_by(name, element, &attributes, has_name);
    let mut asked_for = role_of_attribute(&attributes);
    // Something that can be used stays what it is, whatever the page says about its looks.
    if let Some((Role::GenericContainer, _)) = asked_for {
        let says_more = attributes.has("aria-label") || attributes.has("aria-labelledby");
        if is_focusable || says_more {
            asked_for = None;
        }
    }
    // A part of the page without a name says nothing.
    if matches!(asked_for, Some((Role::Region | Role::Form, _))) && !has_name {
        asked_for = None;
    }
    let role = asked_for.as_ref().map_or(own_role, |(role, _)| *role);
    let aria = asked_for.as_ref().map(|(_, name)| name.as_str());
    let role = match (role, aria) {
        // Which of the fields for text it is says the element better.
        (Role::TextInput, Some(_)) if is_field(own_role) => own_role,
        (Role::TextInput, Some(_)) if attributes.flag("aria-multiline") == Some(true) => {
            Role::MultilineTextInput
        },
        (Role::TextInput, Some(_)) if name == "textarea" => Role::MultilineTextInput,
        (Role::ComboBox, Some(_)) if is_field(own_role) => Role::EditableComboBox,
        // A box for writing with letters in all shapes.
        (Role::GenericContainer, _) if is_editable(&attributes) && name != "body" => {
            Role::MultilineTextInput
        },
        (role, _) => role,
    };

    let mut node = Node::new(role);
    node.set_html_tag(&*element.local_name().to_ascii_lowercase());
    if let Some(id) = attributes.text("id") {
        node.set_author_id(id);
    }

    // States
    if is_disabled || attributes.flag("aria-disabled") == Some(true) {
        node.set_disabled();
    }
    let is_checkable = matches!(
        role,
        Role::CheckBox |
            Role::RadioButton |
            Role::Switch |
            Role::MenuItemCheckBox |
            Role::MenuItemRadio
    );
    let by_aria = |name| match attributes.get(name).map(str::trim) {
        Some("true") => Some(Toggled::True),
        Some("mixed") => Some(Toggled::Mixed),
        Some("false") => Some(Toggled::False),
        _ => None,
    };
    let kind = (name == "input").then(|| input_type(&attributes));
    if matches!(kind.as_deref(), Some("checkbox" | "radio")) {
        node.set_toggled(if facts.state.contains(ElementState::INDETERMINATE) && kind.as_deref() == Some("checkbox") {
            Toggled::Mixed
        } else {
            Toggled::from(facts.state.contains(ElementState::CHECKED))
        });
    } else if is_checkable {
        node.set_toggled(by_aria("aria-checked").unwrap_or(Toggled::False));
    } else if role == Role::Button && let Some(pressed) = by_aria("aria-pressed") {
        node.set_toggled(pressed);
    }
    if let Some(selected) = attributes.flag("aria-selected") {
        node.set_selected(selected);
    } else if matches!(role, Role::Tab) {
        node.set_selected(false);
    }
    match (name, attributes.flag("aria-expanded")) {
        (_, Some(expanded)) => node.set_expanded(expanded),
        ("details", None) => node.set_expanded(attributes.has("open")),
        ("summary", None) => {
            #[expect(unsafe_code)]
            let parent = unsafe { element.as_node().dangerous_dom_parent() };
            if let Some(parent) = parent.and_then(|parent| parent.as_element()) &&
                parent.local_name() == &local_name!("details")
            {
                node.set_expanded(Attributes(&parent).has("open"));
            }
        },
        ("select", None) if role == Role::ComboBox => {
            node.set_expanded(facts.state.contains(ElementState::OPEN));
        },
        _ => {},
    }
    let is_own_field = matches!(name, "input" | "textarea" | "select");
    if attributes.flag("aria-required") == Some(true) ||
        (is_own_field && attributes.has("required"))
    {
        node.set_required();
    }
    match attributes.get("aria-invalid").map(str::trim) {
        Some("grammar") => node.set_invalid(Invalid::Grammar),
        Some("spelling") => node.set_invalid(Invalid::Spelling),
        Some("" | "false") => {},
        Some(_) => node.set_invalid(Invalid::True),
        None if facts.state.contains(ElementState::USER_INVALID) => {
            node.set_invalid(Invalid::True);
        },
        None => {},
    }
    if attributes.flag("aria-readonly") == Some(true) ||
        (matches!(name, "input" | "textarea") && attributes.has("readonly"))
    {
        node.set_read_only();
    }
    if attributes.flag("aria-busy") == Some(true) {
        node.set_busy();
    }
    if attributes.flag("aria-modal") == Some(true) || facts.state.contains(ElementState::MODAL) {
        node.set_modal();
    }
    if attributes.flag("aria-multiselectable") == Some(true) ||
        (name == "select" && attributes.has("multiple"))
    {
        node.set_multiselectable();
    }
    match attributes.get("aria-current").map(str::trim) {
        None | Some("" | "false") => {},
        Some("page") => node.set_aria_current(AriaCurrent::Page),
        Some("step") => node.set_aria_current(AriaCurrent::Step),
        Some("location") => node.set_aria_current(AriaCurrent::Location),
        Some("date") => node.set_aria_current(AriaCurrent::Date),
        Some("time") => node.set_aria_current(AriaCurrent::Time),
        Some(_) => node.set_aria_current(AriaCurrent::True),
    }
    match attributes.get("aria-haspopup").map(str::trim) {
        Some("true" | "menu") => node.set_has_popup(HasPopup::Menu),
        Some("listbox") => node.set_has_popup(HasPopup::Listbox),
        Some("tree") => node.set_has_popup(HasPopup::Tree),
        Some("grid") => node.set_has_popup(HasPopup::Grid),
        Some("dialog") => node.set_has_popup(HasPopup::Dialog),
        _ => {},
    }
    match attributes.get("aria-orientation").map(str::trim) {
        Some("horizontal") => node.set_orientation(Orientation::Horizontal),
        Some("vertical") => node.set_orientation(Orientation::Vertical),
        _ if role == Role::Slider => node.set_orientation(Orientation::Horizontal),
        _ => {},
    }
    match attributes.get("aria-sort").map(str::trim) {
        Some("ascending") => node.set_sort_direction(SortDirection::Ascending),
        Some("descending") => node.set_sort_direction(SortDirection::Descending),
        Some("other") => node.set_sort_direction(SortDirection::Other),
        _ => {},
    }
    // News that are read out by themselves.
    let live = match (attributes.get("aria-live").map(str::trim), role) {
        (Some("polite"), _) => Some(Live::Polite),
        (Some("assertive"), _) => Some(Live::Assertive),
        (Some("off"), _) => Some(Live::Off),
        (_, Role::Alert) => Some(Live::Assertive),
        (_, Role::Status | Role::Log) => Some(Live::Polite),
        _ => None,
    };
    if let Some(live) = live {
        node.set_live(live);
    }
    let is_whole = attributes.flag("aria-atomic");
    if is_whole == Some(true) ||
        (is_whole.is_none() && matches!(role, Role::Alert | Role::Status))
    {
        node.set_live_atomic();
    }
    if let Some(description) = attributes.text("aria-roledescription") {
        node.set_role_description(description);
    }
    if let Some(keys) = attributes.text("aria-keyshortcuts") {
        node.set_keyboard_shortcut(keys);
    }
    if let Some(key) = attributes.text("accesskey") {
        node.set_access_key(key);
    }
    if let Some(language) = attributes.text("lang") {
        node.set_language(language);
    }

    // Numbers. They count from one, and AccessKit from nought.
    let level = attributes.count("aria-level").filter(|level| *level > 0);
    if let Some(level) = level {
        node.set_level(level - 1);
    } else if role == Role::Heading {
        let own = name.strip_prefix('h').and_then(|level| level.parse::<usize>().ok());
        node.set_level(own.unwrap_or(2).saturating_sub(1));
    }
    if let Some(position) = attributes.count("aria-posinset").filter(|count| *count > 0) {
        node.set_position_in_set(position - 1);
    }
    if let Some(size) = attributes.count("aria-setsize") {
        node.set_size_of_set(size);
    }
    if let Some(count) = attributes.count("aria-rowcount") {
        node.set_row_count(count);
    }
    if let Some(count) = attributes.count("aria-colcount") {
        node.set_column_count(count);
    }

    for (name, aria, set) in [
        ("rowspan", "aria-rowspan", Node::set_row_span as fn(&mut Node, usize)),
        ("colspan", "aria-colspan", Node::set_column_span),
    ] {
        let span = attributes.count(aria).or_else(|| attributes.count(name));
        if let Some(span) = span.filter(|span| *span > 1) {
            set(&mut node, span);
        }
    }

    // Values
    let mut value = facts.value.clone();
    if name == "select" {
        let (mut texts, mut first) = (Vec::new(), None);
        chosen_options(element.as_node(), &mut texts, &mut first);
        if texts.is_empty() && role == Role::ComboBox {
            texts.extend(first);
        }
        value = Some(texts.join(", "));
    }
    let has_range = matches!(
        role,
        Role::Slider |
            Role::SpinButton |
            Role::ProgressIndicator |
            Role::Meter |
            Role::ScrollBar |
            Role::Splitter
    );
    if has_range {
        let own = |name| (kind.is_some() || name != "min").then(|| attributes.number(name)).flatten();
        let number = match name {
            "input" => value.as_deref().and_then(|value| value.trim().parse().ok()),
            "progress" | "meter" => attributes.number("value"),
            _ => None,
        };
        let is_range = matches!(name, "progress" | "meter") || kind.as_deref() == Some("range");
        let most = if kind.as_deref() == Some("range") { 100.0 } else { 1.0 };
        let min = attributes.number("aria-valuemin").or_else(|| own("min"));
        let max = attributes.number("aria-valuemax").or_else(|| own("max"));
        if let Some(min) = min.or(is_range.then_some(0.0)) {
            node.set_min_numeric_value(min);
        }
        if let Some(max) = max.or(is_range.then_some(most)) {
            node.set_max_numeric_value(max);
        }
        if let Some(number) = attributes.number("aria-valuenow").or(number) {
            node.set_numeric_value(number);
        }
        if name == "input" {
            node.set_numeric_value_step(attributes.number("step").unwrap_or(1.0));
        }
    }
    let spoken = attributes.text("aria-valuetext");
    if let Some(spoken) = &spoken {
        node.set_value(spoken.clone());
    } else if is_field(role) || matches!(role, Role::ComboBox | Role::ListBox | Role::ColorWell) {
        if let Some(value) = &value {
            node.set_value(value.clone());
        }
    }
    if let Some((start, end)) = facts.selection &&
        is_field(role)
    {
        // The browser puts in the pieces of text that it makes of the value.
        let position = |character_index| TextPosition {
            node: accesskit::NodeId(0),
            character_index,
        };
        node.set_text_selection(TextSelection {
            anchor: position(start),
            focus: position(end),
        });
    }
    let placeholder = (attributes.text("placeholder"))
        .or_else(|| attributes.text("aria-placeholder"))
        .filter(|_| is_field(role));
    if let Some(placeholder) = &placeholder {
        node.set_placeholder(placeholder.clone());
    }
    if role == Role::Link && let Some(address) = attributes.get("href") {
        node.set_url(address);
    }

    // What can be done with it
    if is_focusable {
        node.add_action(Action::Focus);
        node.add_action(Action::Blur);
    }
    let is_native = matches!(name, "button" | "input" | "select" | "summary" | "label") ||
        (matches!(name, "a" | "area") && attributes.has("href"));
    if !is_disabled &&
        !is_field(role) &&
        role != Role::Slider &&
        (is_native || is_pressed_to_use(role) || attributes.has("onclick"))
    {
        node.add_action(Action::Click);
    }
    if node.is_expanded().is_some() && !is_disabled {
        node.add_action(Action::Expand);
        node.add_action(Action::Collapse);
    }
    let can_write = !is_disabled && !node.is_read_only();
    if can_write && matches!(name, "input" | "textarea") && (is_field(role) || has_range) {
        node.add_action(Action::SetValue);
        if has_range {
            node.add_action(Action::Increment);
            node.add_action(Action::Decrement);
        }
    }
    if matches!(name, "input" | "textarea") && is_field(role) {
        node.add_action(Action::SetTextSelection);
    }
    node.add_action(Action::ScrollIntoView);
    node.add_action(Action::ShowContextMenu);

    // Names
    let own = match name {
        "img" | "area" => attributes.text("alt"),
        "input" => match kind.as_deref() {
            Some("submit") => Some(attributes.text("value").unwrap_or("Submit".into())),
            Some("reset") => Some(attributes.text("value").unwrap_or("Reset".into())),
            Some("button") => attributes.text("value"),
            Some("image") => (attributes.text("alt"))
                .or_else(|| attributes.text("value"))
                .or(Some("Submit".into())),
            _ => None,
        },
        "optgroup" | "option" | "track" => attributes.text("label"),
        _ => None,
    };
    let names = NameParts {
        id: attributes.text("id"),
        scope: element.scope_of_ids(),
        labelled_by,
        described_by: attributes.ids("aria-describedby"),
        aria_label,
        aria_description: attributes.text("aria-description"),
        own,
        title,
        placeholder,
        label_for: (name == "label").then(|| attributes.text("for")),
        is_labelable: matches!(
            name,
            "button" | "input" | "meter" | "output" | "progress" | "select" | "textarea"
        ),
        active_descendant: attributes.text("aria-activedescendant"),
        value: spoken.or(value).filter(|_| {
            is_field(role) || matches!(role, Role::ComboBox | Role::ListBox | Role::Slider)
        }),
        // They count from one.
        place: (
            attributes.count("aria-rowindex").and_then(|row| row.checked_sub(1)),
            attributes.count("aria-colindex").and_then(|column| column.checked_sub(1)),
        ),
        sizes: (
            attributes.count("aria-rowcount"),
            attributes.count("aria-colcount"),
        ),
        has_own_place: attributes.has("aria-posinset") || attributes.has("aria-setsize"),
        is_block: false,
    };
    // Something that has the focus must not disappear; the tree looks after that.
    let is_hidden = attributes.flag("aria-hidden") == Some(true) ||
        attributes.has("inert") ||
        kind.as_deref() == Some("hidden");
    Properties {
        node,
        names,
        is_hidden,
    }
}

fn role_of_element_by(
    name: &str,
    element: &ServoLayoutElement<'_>,
    attributes: &Attributes<'_, '_>,
    has_name: bool,
) -> Role {
    if name.is_empty() {
        return match &**element.local_name() {
            "math" => Role::Math,
            _ => Role::GenericContainer,
        };
    }
    if name == "img" {
        let is_only_nice = attributes.get("alt") == Some("") && !has_name;
        return if is_only_nice { Role::GenericContainer } else { Role::Image };
    }
    role_of_element(element, attributes, has_name)
}
