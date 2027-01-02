/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::sync::LazyLock;

use accesskit::Role;
use bitflags::bitflags;
use rustc_hash::FxHashMap;
use style::Atom;

bitflags! {
    #[derive(Clone, Copy, Default, Debug, Eq, PartialEq)]
    pub struct AccessibilityDamage: u16 {
        /// The properties of this node (other than children) have changed.
        const Node = 1 << 0;
        /// Children have been added to or removed from this node.
        const Children = 1 << 1;
        /// This node and its descendants have bounds damage from layout.
        const Layout = 1 << 2;
    }
}
malloc_size_of::malloc_size_of_is_0!(AccessibilityDamage);

/// A map from ARIA role name to the corresponding [`Role`] in AccessKit.
pub static ARIA_ROLE_TO_ACCESSKIT_ROLE: LazyLock<FxHashMap<Atom, Role>> = LazyLock::new(|| {
    [
        (Atom::from("alert"), Role::Alert),
        (Atom::from("article"), Role::Article),
        (Atom::from("banner"), Role::Banner),
        (Atom::from("blockquote"), Role::Blockquote),
        (Atom::from("caption"), Role::Caption),
        (Atom::from("code"), Role::Code),
        (Atom::from("complementary"), Role::Complementary),
        (Atom::from("contentinfo"), Role::ContentInfo),
        (Atom::from("definition"), Role::Definition),
        (Atom::from("deletion"), Role::ContentDeletion),
        (Atom::from("directory"), Role::List),
        (Atom::from("document"), Role::Document),
        (Atom::from("emphasis"), Role::Emphasis),
        (Atom::from("feed"), Role::Feed),
        (Atom::from("figure"), Role::Figure),
        (Atom::from("generic"), Role::GenericContainer),
        (Atom::from("heading"), Role::Heading),
        (Atom::from("insertion"), Role::ContentInsertion),
        (Atom::from("link"), Role::Link),
        (Atom::from("list"), Role::List),
        (Atom::from("log"), Role::Log),
        (Atom::from("main"), Role::Main),
        (Atom::from("math"), Role::Math),
        (Atom::from("navigation"), Role::Navigation),
        (Atom::from("none"), Role::GenericContainer),
        (Atom::from("note"), Role::Note),
        (Atom::from("paragraph"), Role::Paragraph),
        (Atom::from("presentation"), Role::GenericContainer),
        (Atom::from("rowgroup"), Role::RowGroup),
        (Atom::from("search"), Role::Search),
        (Atom::from("separator"), Role::Splitter),
        (Atom::from("status"), Role::Status),
        (Atom::from("strong"), Role::Strong),
        // (Atom::from("subscript"), Role::Subscript), // no corresponding accesskit role.
        // (Atom::from("superscript"), Role::Superscript), // no corresponding accesskit role.
        (Atom::from("term"), Role::Term),
        (Atom::from("time"), Role::Time),
        (Atom::from("timer"), Role::Timer),
        // Added for Sanderling.
        (Atom::from("alertdialog"), Role::AlertDialog),
        (Atom::from("application"), Role::Application),
        (Atom::from("button"), Role::Button),
        (Atom::from("cell"), Role::Cell),
        (Atom::from("checkbox"), Role::CheckBox),
        (Atom::from("columnheader"), Role::ColumnHeader),
        (Atom::from("combobox"), Role::ComboBox),
        (Atom::from("comment"), Role::Comment),
        (Atom::from("dialog"), Role::Dialog),
        (Atom::from("doc-footnote"), Role::DocFootnote),
        (Atom::from("doc-noteref"), Role::DocNoteRef),
        (Atom::from("doc-toc"), Role::DocToc),
        (Atom::from("form"), Role::Form),
        (Atom::from("grid"), Role::Grid),
        (Atom::from("gridcell"), Role::GridCell),
        (Atom::from("group"), Role::Group),
        (Atom::from("image"), Role::Image),
        (Atom::from("img"), Role::Image),
        (Atom::from("listbox"), Role::ListBox),
        (Atom::from("listitem"), Role::ListItem),
        (Atom::from("mark"), Role::Mark),
        (Atom::from("marquee"), Role::Marquee),
        (Atom::from("menu"), Role::Menu),
        (Atom::from("menubar"), Role::MenuBar),
        (Atom::from("menuitem"), Role::MenuItem),
        (Atom::from("menuitemcheckbox"), Role::MenuItemCheckBox),
        (Atom::from("menuitemradio"), Role::MenuItemRadio),
        (Atom::from("meter"), Role::Meter),
        (Atom::from("option"), Role::ListBoxOption),
        (Atom::from("progressbar"), Role::ProgressIndicator),
        (Atom::from("radio"), Role::RadioButton),
        (Atom::from("radiogroup"), Role::RadioGroup),
        (Atom::from("region"), Role::Region),
        (Atom::from("row"), Role::Row),
        (Atom::from("rowheader"), Role::RowHeader),
        (Atom::from("scrollbar"), Role::ScrollBar),
        (Atom::from("searchbox"), Role::SearchInput),
        (Atom::from("sectionfooter"), Role::SectionFooter),
        (Atom::from("sectionheader"), Role::SectionHeader),
        (Atom::from("slider"), Role::Slider),
        (Atom::from("spinbutton"), Role::SpinButton),
        (Atom::from("suggestion"), Role::Suggestion),
        (Atom::from("switch"), Role::Switch),
        (Atom::from("tab"), Role::Tab),
        (Atom::from("table"), Role::Table),
        (Atom::from("tablist"), Role::TabList),
        (Atom::from("tabpanel"), Role::TabPanel),
        (Atom::from("textbox"), Role::TextInput),
        (Atom::from("toolbar"), Role::Toolbar),
        (Atom::from("tooltip"), Role::Tooltip),
        (Atom::from("tree"), Role::Tree),
        (Atom::from("treegrid"), Role::TreeGrid),
        (Atom::from("treeitem"), Role::TreeItem),
    ]
    .into_iter()
    .collect()
});

/// The inverse of the map above, i.e. a map from supported AccessKit role to the corresponding ARIA
/// role.
///
/// This is created by inverting the map above to ensure consistency, then for roles where multiple
/// ARIA roles map to the same AccessKit role an explicit entry is added.
pub static ACCESSKIT_ROLE_TO_ARIA_ROLE: LazyLock<FxHashMap<Role, Atom>> = LazyLock::new(|| {
    let mut accesskit_to_aria: FxHashMap<Role, Atom> = ARIA_ROLE_TO_ACCESSKIT_ROLE
        .iter()
        .map(|(aria_role, accesskit_role)| (*accesskit_role, aria_role.clone()))
        .collect();
    // Note: AccessKit doesn't expose nodes with the `GenericContainer` role by default, so it acts
    // more like ARIA's `none`/`presentation` role.
    accesskit_to_aria.insert(Role::GenericContainer, Atom::from("none"));
    accesskit_to_aria.insert(Role::Image, Atom::from("img"));
    accesskit_to_aria.insert(Role::List, Atom::from("list"));
    // Added for Sanderling: those that only elements have.
    for (role, name) in [
        (Role::DateInput, "textbox"),
        (Role::DateTimeInput, "textbox"),
        (Role::DescriptionList, "list"),
        (Role::DisclosureTriangle, "button"),
        (Role::EditableComboBox, "combobox"),
        (Role::EmailInput, "textbox"),
        (Role::FigureCaption, "caption"),
        (Role::MonthInput, "textbox"),
        (Role::MultilineTextInput, "textbox"),
        (Role::PasswordInput, "textbox"),
        (Role::PhoneNumberInput, "textbox"),
        (Role::RootWebArea, "document"),
        (Role::TimeInput, "textbox"),
        (Role::UrlInput, "textbox"),
        (Role::WeekInput, "textbox"),
    ] {
        accesskit_to_aria.insert(role, Atom::from(name));
    }
    accesskit_to_aria
});
