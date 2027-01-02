//! What somebody wants to get done, as a short list on the start page.
//!
//! It is in a file of its own next to the settings, and nowhere else. No page, extension or agent
//! gets it. What is done stays until the end of the day, so that it can be taken back.
//!
//! One of them can be the main focus of the day, which comes first.

use std::cell::RefCell;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use sanderling::whole_file;
use serde::{Deserialize, Serialize};

use crate::mood;

const FILE: &str = "todo.json";
/// More than this is no list for a new tab.
const MOST: usize = 200;
/// Letters. The page shows one line of it.
const LONGEST: usize = 300;
/// Bytes. A larger file is not one of ours.
const LARGEST: u64 = 1 << 20;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Task {
    /// Only while the browser runs.
    #[serde(skip)]
    pub id: u64,
    pub text: String,
    /// The day on which it was done, by its number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done: Option<i32>,
    /// The day of which it is the main focus.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<i32>,
}

#[derive(Default)]
struct List {
    tasks: Vec<Task>,
    /// None before it was read, and where nothing may be kept.
    path: Option<PathBuf>,
    last_id: u64,
    /// Changes with the list.
    number: u32,
}

thread_local! {
    static LIST: RefCell<List> = RefCell::default();
}

/// Reads the list, the first time.
pub fn open(folder: &Path) {
    LIST.with_borrow_mut(|list| {
        if list.path.is_none() {
            list.read(folder.join(FILE));
        }
    });
}

/// The main focus of today, and the others: those to do first, and then those done today.
pub fn tasks() -> (Option<Task>, Vec<Task>) {
    LIST.with_borrow(|list| list.shown(mood::day()))
}

/// How many are left to do.
pub fn left() -> usize {
    LIST.with_borrow(|list| list.tasks.iter().filter(|task| task.done.is_none()).count())
}

/// Another one after each change.
pub fn number() -> u32 {
    LIST.with_borrow(|list| list.number)
}

/// The first one of a day is its main focus, and the others come right after that. Returns whether
/// there was something to add.
pub fn add(text: &str) -> bool {
    LIST.with_borrow_mut(|list| list.add(text, mood::day()) && list.changed())
}

/// Done, or not after all.
pub fn turn(id: u64) {
    LIST.with_borrow_mut(|list| {
        if let Some(task) = list.tasks.iter_mut().find(|task| task.id == id) {
            task.done = if task.done.is_some() { None } else { Some(mood::day()) };
            list.changed();
        }
    });
}

/// Moves one that is not done: before so many of the others that are left, or to be the main focus.
pub fn place(id: u64, before: Option<usize>) {
    LIST.with_borrow_mut(|list| {
        list.place(id, before, mood::day());
        list.changed();
    });
}

pub fn remove(id: u64) {
    LIST.with_borrow_mut(|list| {
        list.tasks.retain(|task| task.id != id);
        list.changed();
    });
}

/// One line that can be shown.
fn clean(text: &str) -> String {
    // Such as those that turn the direction of everything after them around.
    let is_hidden = |letter: char| matches!(letter, '\u{200b}' | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}');
    let plain: String = text.chars().map(|letter| if letter.is_control() || is_hidden(letter) { ' ' } else { letter }).collect();
    let words = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    words.chars().take(LONGEST).collect()
}

impl List {
    fn read(&mut self, path: PathBuf) {
        let is_small = std::fs::metadata(&path).map_or(true, |about| about.len() <= LARGEST);
        match if is_small { whole_file::read(&path) } else { Ok(Vec::new()) } {
            Ok(bytes) => match serde_json::from_slice::<Vec<Task>>(&bytes) {
                // Other programs can have changed it.
                Ok(tasks) => {
                    for task in tasks.into_iter().take(MOST) {
                        let text = clean(&task.text);
                        if !text.is_empty() {
                            self.last_id += 1;
                            self.tasks.push(Task { id: self.last_id, text, ..task });
                        }
                    }
                }
                Err(_) => {
                    // Not why, as that could say what is in it.
                    eprintln!("sanderling: the to-do list could not be read, and is set aside");
                    // Writing must not take away what somebody could still rescue. Only the last one
                    // is kept.
                    let _ = std::fs::rename(&path, path.with_extension("unreadable.json"));
                }
            },
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => {
                eprintln!("sanderling: could not read the to-do list: {error}");
                // The next time may be better, and an empty list must not take its place.
                return;
            }
        }
        self.path = Some(path);
        self.number += 1;
    }

    fn shown(&self, today: i32) -> (Option<Task>, Vec<Task>) {
        let is_there = |task: &&Task| task.done.is_none_or(|day| day == today);
        let focus = self.tasks.iter().filter(is_there).find(|task| task.focus == Some(today));
        let others = || self.tasks.iter().filter(|task| focus.is_none_or(|focus| focus.id != task.id));
        let left = others().filter(|task| task.done.is_none());
        let done = others().filter(|task| task.done == Some(today));
        (focus.cloned(), left.chain(done).cloned().collect())
    }

    fn place(&mut self, id: u64, before: Option<usize>, today: i32) {
        let Some(from) = self.tasks.iter().position(|task| task.id == id && task.done.is_none()) else { return };
        let mut task = self.tasks.remove(from);
        let Some(before) = before else {
            // The one before it becomes the first of the others.
            if let Some(old) = self.tasks.iter().position(|task| task.focus == Some(today)) {
                let old = self.tasks.remove(old);
                self.tasks.insert(0, Task { focus: None, ..old });
            }
            task.focus = Some(today);
            return self.tasks.insert(0, task);
        };
        task.focus = None;
        let others = self.tasks.iter().enumerate().filter(|(_, task)| task.done.is_none() && task.focus != Some(today));
        let to = others.map(|(index, _)| index).nth(before).unwrap_or(self.tasks.len());
        self.tasks.insert(to, task);
    }

    fn add(&mut self, text: &str, today: i32) -> bool {
        let text = clean(text);
        if text.is_empty() || self.tasks.len() >= MOST {
            return false;
        }
        self.last_id += 1;
        let has_focus = self.tasks.iter().any(|task| task.focus == Some(today));
        self.tasks.insert(0, Task { id: self.last_id, text, done: None, focus: (!has_focus).then_some(today) });
        true
    }

    /// Keeps it. What was done on another day goes.
    fn changed(&mut self) -> bool {
        let today = mood::day();
        self.tasks.retain(|task| task.done.is_none_or(|day| day == today));
        self.number += 1;
        if let Some(path) = &self.path
            && let Err(error) = serde_json::to_vec_pretty(&self.tasks).map_err(Into::into).and_then(|bytes| whole_file::write(path, &bytes))
        {
            eprintln!("sanderling: could not save the to-do list: {error}");
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_what_is_left_to_do() {
        let folder = std::env::temp_dir().join(format!("sanderling-todo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        open(&folder);
        assert!(!add(" \n ") && tasks().0.is_none());
        assert!(add(" Water\nthe  tulips ") && add("Call Ada") && add("Buy milk"));
        let texts = || {
            let (focus, others) = tasks();
            let others: Vec<String> = others.into_iter().map(|task| task.text).collect();
            (focus.map(|task| task.text).unwrap_or_default(), others.join(", "))
        };
        let (first, others) = tasks();
        let first = first.unwrap();
        assert_eq!(texts(), ("Water the tulips".into(), "Buy milk, Call Ada".into()), "new ones come first");
        turn(others[0].id);
        assert_eq!((left(), texts().1), (2, "Call Ada, Buy milk".into()), "what is done comes last");
        turn(others[0].id);
        place(others[1].id, None);
        assert_eq!(texts(), ("Call Ada".into(), "Water the tulips, Buy milk".into()));
        place(first.id, Some(1));
        assert_eq!(texts().1, "Buy milk, Water the tulips");
        place(others[1].id, Some(1));
        assert_eq!(texts(), (String::new(), "Buy milk, Call Ada, Water the tulips".into()), "today has none then");
        place(first.id, None);
        for other in others {
            remove(other.id);
        }
        turn(first.id);
        assert_eq!((left(), texts().0), (0, "Water the tulips".into()));

        let path = folder.join(FILE);
        let mut again = List::default();
        again.read(path.clone());
        assert!(again.tasks[0].focus.is_some());
        assert!(again.tasks.len() == 1 && again.tasks[0].done.is_some());
        assert!(again.shown(mood::day() + 1) == (None, Vec::new()), "gone on the next day");

        // Another program has been there.
        let many: Vec<_> = (0..MOST + 50).map(|_| serde_json::json!({ "text": format!("a\u{202e}b\n{}", "c".repeat(900)) })).collect();
        std::fs::write(&path, serde_json::to_vec(&many).unwrap()).unwrap();
        let mut changed = List::default();
        changed.read(path.clone());
        assert_eq!((changed.tasks.len(), changed.tasks[0].text.chars().count()), (MOST, LONGEST));
        assert!(changed.tasks[0].text.starts_with("a b cc"));

        std::fs::write(&path, format!("[{}]", " ".repeat(2 << 20))).unwrap();
        let mut large = List::default();
        large.read(path.clone());
        assert!(!path.exists());

        std::fs::write(&path, "{").unwrap();
        let mut broken = List::default();
        broken.read(path.clone());
        assert!(broken.tasks.is_empty() && !path.exists() && folder.join("todo.unreadable.json").exists());
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn has_limits() {
        let mut list = List::default();
        assert!(list.add(&"a".repeat(1000), 1) && list.tasks[0].text.len() == LONGEST);
        for _ in 1..MOST {
            assert!(list.add("more", 1));
        }
        assert!(!list.add("too much", 1));
        assert_eq!(clean("\u{2067}one\u{2028}two\u{2069}\u{0}three\r\n"), "one two three");
    }
}
