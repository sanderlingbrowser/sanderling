//! Whether a page fits a task.

use url::Url;

use crate::model::{Meaning, Model, likeness};
use crate::sites::{self, Site};

/// What people do instead of their work. A page has to be closer to the work than to these.
const PASTIMES: [&str; 14] = [
    "playing a video game online",
    "watching funny entertainment videos",
    "celebrity gossip and social media feed",
    "shopping for products",
    "watching sports highlights",
    "roleplay chat with AI characters",
    "music and movies streaming",
    "video game gameplay and walkthrough videos",
    "funny moments and fails compilation",
    "I tried the hardest challenge and got the best level",
    "ranking the best and worst of everything",
    "new trailer, leaks and release date",
    "inside a celebrity's house tour",
    "insane montage, best goals and plays",
];
/// A page that is less close than this does not fit. A little below zero, as a question about a page
/// that does belong to the work costs more than one that is missed. See examples/cases.rs.
pub const LIMIT: f32 = -0.02;
/// How much closer a page has to be on a site for playing, or if it says that it is about that.
const FUN: f32 = 0.16;
const PLAY: f32 = 0.10;
const GAME: f32 = 0.20;
/// How much further away a page may be if it teaches something.
const LESSON: f32 = 0.08;
/// Another page that the user has said belongs to the work counts almost like the work.
const ALLOWED: f32 = 0.08;
/// In letters. The model reads only the start.
const LONGEST: usize = 400;

/// What a page says about itself. All of it is the page's own claim.
#[derive(Clone, Debug)]
pub struct Page {
    pub url: Url,
    pub title: String,
    pub about: String,
}

pub struct Judge {
    model: Option<Model>,
    pastimes: Vec<Meaning>,
    task: String,
    /// The task and its parts.
    wanted: Vec<Meaning>,
    /// The pages that the user has allowed.
    allowed: Vec<Meaning>,
}

impl Judge {
    /// Without a model, only what is known about sites counts.
    pub fn new(model: Option<Model>, task: &str) -> Self {
        let meanings = |texts: &[&str]| -> Vec<Meaning> {
            model.iter().flat_map(|model| texts.iter().map(|text| model.meaning(text))).collect()
        };
        Self {
            pastimes: meanings(&PASTIMES),
            wanted: meanings(&[task]),
            task: task.to_owned(),
            allowed: Vec::new(),
            model,
        }
    }

    pub fn has_model(&self) -> bool {
        self.model.is_some()
    }

    /// For judging by another task.
    pub fn into_model(self) -> Option<Model> {
        self.model
    }

    /// The user has said that this page belongs to the work. Those that are like it do too.
    pub fn allow(&mut self, page: &Page) {
        if let Some(model) = &self.model {
            self.allowed.push(model.meaning(&text(page)));
        }
    }

    pub fn fits(&self, page: &Page) -> bool {
        self.closeness(page).is_none_or(|closeness| closeness >= LIMIT)
    }

    /// How much closer a page is to the work than to something else. None for what belongs to every
    /// work.
    pub fn closeness(&self, page: &Page) -> Option<f32> {
        let kind = sites::kind(&page.url);
        if kind == Site::Tool {
            return None;
        }
        let text = text(page);
        // Who writes about a game, or makes one, has to read about games.
        let is_about_games = sites::is_play(&self.task) || sites::is_game(&self.task);
        let is_play = sites::is_play(&text) && !is_about_games;
        let is_game = sites::is_game(&text) && !is_about_games;
        let Some(model) = &self.model else {
            return (kind == Site::Fun || is_play || is_game).then_some(f32::MIN);
        };
        let meaning = model.meaning(&text);
        let closest = |all: &[Meaning]| {
            all.iter().map(|one| likeness(one, &meaning)).fold(f32::MIN, f32::max)
        };
        let work = closest(&self.wanted).max(closest(&self.allowed) - ALLOWED);
        let mut closeness = work - closest(&self.pastimes);
        if kind == Site::Fun {
            closeness -= FUN;
        }
        if is_play {
            closeness -= PLAY;
        } else if kind != Site::Fun && !is_game && sites::is_lesson(&text) {
            closeness += LESSON;
        }
        if is_game {
            closeness -= GAME;
        }
        Some(closeness)
    }
}

/// What the model reads. In a page with results, the words of the search say the most.
fn text(page: &Page) -> String {
    let text = match sites::search(&page.url) {
        Some(words) => words,
        None => format!("{}. {}", without_site(&page.title), page.about),
    };
    text.chars().take(LONGEST).collect()
}

/// The name of a large site says nothing about the page.
fn without_site(title: &str) -> &str {
    const SITES: [&str; 3] = [" - YouTube", " - Wikipedia", " - Google Search"];
    let title = title.trim();
    SITES.iter().find_map(|site| title.strip_suffix(site)).unwrap_or(title)
}
