//! Makes the best of a text with mistakes, as models write them.

use crate::scene::Scene;
use crate::wish::color_named;

/// Leaves out lines that cannot be read and adds colors that were forgotten. Gives the text that
/// can be read, how many lines are gone, or nothing if too little is left.
pub fn mend(text: &str) -> Option<(String, usize)> {
    let mut lines: Vec<String> = text.lines().take(400).map(str::to_string).collect();
    let mut gone = 0;
    for _ in 0..120 {
        let whole = lines.join("\n");
        let error = match Scene::parse(&whole) {
            Ok(_) => return Some((whole, gone)),
            Err(error) => error,
        };
        if error.line == 0 || error.line > lines.len() {
            return None;
        }
        match error.what.strip_prefix("no color ") {
            Some(name) => lines.insert(0, format!("color {name} {}", color_named(name))),
            None => {
                lines.remove(error.line - 1);
                gone += 1;
            },
        }
    }
    None
}
