//! Trains the model that says whether the link under the mouse is about to be opened
//! (`src/next_page/model.rs`), and compares it with counting, as `link_guesses.rs` does it.
//!
//!     cargo run --release -- SAPIMOUSE-FOLDER [weights.rs]
//!
//! The recordings are those of SapiMouse (https://www.ms.sapientia.ro/~manyi/sapimouse/), 120 people
//! in an exercise. They are not part of this repository. Without them, made-up people take their
//! place, which only shows that the program works.
#[path = "../../../src/next_page/hand.rs"]
mod hand;
mod model;
mod real;
mod sim;

use hand::Inputs;
use model::Net;
use sim::{Episode, Rng};

/// A page that is made ready: when, and for which link.
type Start = (f32, usize);

const WAITS: [f32; 5] = [0.04, 0.08, 0.15, 0.25, 0.4];
const CLICKS: [f32; 5] = [0.1, 0.2, 0.4, 0.5, 0.55];

/// What `link_guesses.rs` does: learns for how long the mouse should be over a link.
struct Counting {
    counts: [(f32, f32); 5],
    worth: f32,
}

impl Counting {
    fn wait(&self) -> Option<f32> {
        let is_worth = |&index: &usize| {
            let (clicked, left) = self.counts[index];
            (clicked + CLICKS[index] * 15.) / (clicked + left + 15.) >= self.worth
        };
        (0..5).find(is_worth).map(|index| WAITS[index])
    }

    fn end(&mut self, time: f32, is_clicked: bool) {
        for (wait, count) in WAITS.iter().zip(&mut self.counts) {
            if *wait <= time {
                *count = (count.0 * 0.97, count.1 * 0.97);
                if is_clicked { count.0 += 1. } else { count.1 += 1. }
            }
        }
    }

    fn run(&mut self, episode: &Episode) -> Vec<Start> {
        let (mut starts, mut over, mut since, mut is_done) = (vec![], None, 0., false);
        for point in &episode.path {
            let now = episode.over(point.x, point.y);
            if now != over {
                if over.is_some() {
                    self.end(point.t - since, false);
                }
                (over, since, is_done) = (now, point.t, false);
            }
            if let (Some(link), false, Some(wait)) = (over, is_done, self.wait())
                && point.t - since >= wait
            {
                starts.push((point.t, link));
                is_done = true;
            }
        }
        if over.is_some() && let Some((at, _)) = episode.press {
            self.end(at - since, true);
        }
        starts
    }
}

fn run_model(net: &Net, threshold: f32, episode: &Episode) -> Vec<Start> {
    let mut starts: Vec<Start> = vec![];
    episode.look(|time, link, inputs, _| {
        let is_there = starts.last().is_some_and(|start| start.1 == link && time - start.0 < 10.);
        if !is_there && net.chance(inputs) >= threshold {
            starts.push((time, link));
        }
    });
    starts
}

fn report(name: &str, episodes: &[Episode], starts: &[Vec<Start>]) {
    let (mut clicks, mut all, mut leads) = (0., 0., vec![]);
    for (episode, starts) in episodes.iter().zip(starts) {
        all += starts.len() as f32;
        if let Some((time, link)) = episode.press {
            clicks += 1.;
            // Only the last page is kept.
            leads.extend(starts.last().filter(|start| start.1 == link).map(|start| time - start.0));
        }
    }
    leads.sort_by(f32::total_cmp);
    let hits = leads.len() as f32;
    println!(
        "{name:22} ready for {:3.0} % of clicks, {:4.0} ms before; pages for nothing per click {:4.2}",
        hits / clicks * 100.,
        leads.get(leads.len() / 2).unwrap_or(&0.) * 1e3,
        (all - hits) / clicks
    );
}

fn main() {
    let mut arguments = std::env::args().skip(1);
    let mut train = match arguments.next() {
        Some(folder) => real::load(folder.as_ref()),
        None => (1..300)
            .map(|seed| {
                let mut random = Rng(seed * 7919);
                let person = sim::Person::new(&mut random);
                (0..20).map(|_| person.visit(&mut random)).collect()
            })
            .collect(),
    };
    let test = train.split_off(train.len() * 2 / 3);
    let others: Vec<Episode> = test.iter().flatten().cloned().collect();
    println!("{} people to train, {} others to test", train.len(), test.len());
    for worth in [0.25, 0.4, 0.5] {
        let run = |person: &Vec<Episode>| {
            let mut counting = Counting { counts: [(0., 0.); 5], worth };
            person.iter().map(|episode| counting.run(episode)).collect::<Vec<_>>()
        };
        report(&format!("counting, {worth}"), &others, &test.iter().flat_map(run).collect::<Vec<_>>());
    }
    let mut examples: Vec<(Inputs, f32)> = vec![];
    for episode in train.iter().flatten() {
        episode.look(|_, _, inputs, is_pressed| examples.push((*inputs, f32::from(u8::from(is_pressed)))));
    }
    let net = Net::train(&examples, 12, 3);
    println!("{} examples, {} numbers in the model", examples.len(), net.size());
    for threshold in [0.25, 0.4, 0.55, 0.7, 0.8] {
        let starts: Vec<_> = others.iter().map(|episode| run_model(&net, threshold, episode)).collect();
        report(&format!("model, {threshold}"), &others, &starts);
    }
    if let Some(file) = arguments.next() {
        std::fs::write(file, net.source()).unwrap();
    }
}
