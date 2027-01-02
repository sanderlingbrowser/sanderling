//! Words to the numbers that the picture model knows.

use std::collections::HashMap;

/// The pieces of words, one in each line: how likely it is, a tab, the piece. Unigram.
pub struct Pieces {
    of: HashMap<String, (usize, f32)>,
    worst: f32,
}

const UNKNOWN: usize = 2;
const END: usize = 1;

impl Pieces {
    pub fn read(text: &str) -> Option<Pieces> {
        let mut of = HashMap::new();
        for (i, line) in text.lines().enumerate() {
            let (likely, piece) = line.split_once('\t')?;
            of.insert(piece.to_string(), (i, likely.parse().ok()?));
        }
        let worst = of.values().map(|v| v.1).fold(0.0, f32::min) - 10.0;
        (of.len() > 1000).then_some(Pieces { of, worst })
    }

    pub fn split(&self, text: &str) -> Vec<usize> {
        let letters: Vec<char> = text
            .split_whitespace()
            .flat_map(|w| std::iter::once('\u{2581}').chain(w.chars()))
            .collect();
        // The best way to get to each letter: how likely, from where, with what.
        let mut best = vec![(f32::MIN, 0, UNKNOWN); letters.len() + 1];
        best[0].0 = 0.0;
        for i in 0..letters.len() {
            let mut piece = String::new();
            for j in i..letters.len().min(i + 20) {
                piece.push(letters[j]);
                let alone = (i == j).then_some((UNKNOWN, self.worst));
                let Some((id, likely)) = self.of.get(&piece).copied().or(alone) else { continue };
                if best[i].0 + likely > best[j + 1].0 {
                    best[j + 1] = (best[i].0 + likely, i, id);
                }
            }
        }
        let (mut out, mut at) = (vec![END], letters.len());
        while at > 0 {
            out.push(best[at].2);
            at = best[at].1;
        }
        out.reverse();
        out
    }
}
