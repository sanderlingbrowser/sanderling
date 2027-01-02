//! What the window with the questions shows, and what the person says.

/// What the window shows. Everything in it is for people.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Step {
    pub title: String,
    pub text: String,
    /// To choose from.
    pub rows: Vec<(Icon, String)>,
    /// Whether there is a box to type a PIN in.
    pub has_field: bool,
    /// For a QR code.
    pub code: Option<String>,
    /// The button that goes on, if there is one.
    pub confirm: Option<&'static str>,
    pub can_go_back: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Icon {
    Computer,
    Key,
    Phone,
    Person,
    None,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Reply {
    Row(usize),
    Typed(String),
    Confirm,
    Back,
}
