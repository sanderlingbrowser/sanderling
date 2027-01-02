//! Recorded hands: SapiMouse, 120 people who pressed on shapes in an exercise. Made-up links are laid
//! under the recordings, so that the press falls on one of them, or on none.
use crate::sim::{Episode, Person, Point, Rect, Rng};
use std::path::Path;
pub fn load(folder: &Path) -> Vec<Vec<Episode>> {
    let mut people: Vec<_> = std::fs::read_dir(folder).unwrap().map(|e| e.unwrap().path()).collect();
    people.sort();
    people.iter().enumerate().map(|(i, person)| {
        let mut r = Rng(i as u64 * 31 + 7);
        let mut files: Vec<_> = std::fs::read_dir(person).unwrap().map(|e| e.unwrap().path()).collect();
        files.sort();
        files.iter().flat_map(|f| episodes(&std::fs::read_to_string(f).unwrap(), &mut r)).collect()
    }).collect()
}
fn episodes(text: &str, r: &mut Rng) -> Vec<Episode> {
    let (mut all, mut raw) = (vec![], Vec::<Point>::new());
    for line in text.lines().skip(1) {
        let c: Vec<_> = line.split(',').collect();
        let [t, _, state, x, y] = c[..] else { continue };
        let (Ok(t), Ok(x), Ok(y)) = (t.parse::<f64>(), x.parse(), y.parse()) else { continue };
        let p = Point { t: (t / 1000.) as f32, x, y };
        match state {
            "Move" => raw.push(p),
            "Pressed" => { raw.push(p); if let Some(e) = episode(&raw, r) { all.push(e) } raw.clear() }
            _ => raw.clear(),
        }
    }
    all
}
fn episode(raw: &[Point], r: &mut Rng) -> Option<Episode> {
    let (first, last) = (raw.first()?, raw.last()?);
    let time = last.t - first.t;
    if !(0.3..20.).contains(&time) { return None }
    // What the browser would see, 60 times a second: the last place known.
    let mut at = 0;
    let path: Vec<_> = (0..=(time * 60.) as usize).map(|i| {
        let t = i as f32 / 60.;
        while at + 1 < raw.len() && raw[at + 1].t - first.t <= t { at += 1 }
        Point { t, x: raw[at].x, y: raw[at].y }
    }).collect();
    let mut links = Person::page(r);
    let is_link = r.next() < 0.6;
    let l = links[(r.next() * links.len() as f32) as usize % links.len()];
    let (dx, dy) = (last.x - l.x - l.w * (0.5 + r.normal() * 0.2).clamp(0.03, 0.97), last.y - l.y - l.h * (0.5 + r.normal() * 0.2).clamp(0.05, 0.95));
    for l in &mut links { l.x += dx; l.y += dy }
    if !is_link { let p = *last; links.retain(|l: &Rect| !l.has(p.x, p.y)) }
    let mut e = Episode { links, path, press: None };
    e.press = e.over(last.x, last.y).map(|link| (time, link));
    Some(e)
}
