//! Made-up people with a mouse, on made-up pages. Movements follow Fitts' law with the smooth speed
//! that hands have. HOW OFTEN people rest on links they do not open is a guess.
use crate::hand::{Hand, Inputs};
pub struct Rng(pub u64);
impl Rng {
    pub fn next(&mut self) -> f32 {
        self.0 = self.0.wrapping_add(0x9E3779B97F4A7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
        ((z ^ (z >> 31)) >> 40) as f32 / (1u64 << 24) as f32
    }
    pub fn normal(&mut self) -> f32 { (-2. * (1. - self.next()).ln()).sqrt() * (self.next() * std::f32::consts::TAU).cos() }
    fn log(&mut self, median: f32, spread: f32) -> f32 { median * (self.normal() * spread).exp() }
}
#[derive(Clone, Copy)]
pub struct Point { pub t: f32, pub x: f32, pub y: f32 }
#[derive(Clone, Copy)]
pub struct Rect { pub x: f32, pub y: f32, pub w: f32, pub h: f32 }
impl Rect { pub fn has(&self, x: f32, y: f32) -> bool { x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h } }
#[derive(Clone)]
pub struct Episode { pub links: Vec<Rect>, pub path: Vec<Point>, pub press: Option<(f32, usize)> }
pub struct Person { slow: f32, aim: f32, restless: f32, reads_along: f32 }
const STEP: f32 = 1. / 60.;
impl Person {
    pub fn new(r: &mut Rng) -> Self {
        Self { slow: r.log(1., 0.25), aim: r.log(0.22, 0.4), restless: 1. + r.next() * 4., reads_along: r.next() * 0.7 }
    }
    pub fn page(r: &mut Rng) -> Vec<Rect> {
        let mut l: Vec<Rect> = (0..8).map(|i| Rect { x: 100. + i as f32 * 110., y: 20., w: 80., h: 30. }).collect();
        match (r.next() * 3.) as u32 {
            0 => for i in 0..12 { l.push(Rect { x: 40. + (i % 4) as f32 * 300., y: 100. + (i / 4) as f32 * 260., w: 270., h: 230. }) },
            1 => for i in 0..20 { l.push(Rect { x: 200., y: 100. + i as f32 * 38., w: 200. + r.next() * 400., h: 22. }) },
            _ => for _ in 0..35 { l.push(Rect { x: 200. + r.next() * 700., y: 100. + (r.next() * 30.).floor() * 26., w: 40. + r.next() * 110., h: 20. }) },
        }
        l
    }
    fn go(&self, r: &mut Rng, path: &mut Vec<Point>, to: (f32, f32), width: f32) {
        // A first movement that falls a little short, then a smaller one.
        for part in 0..2 {
            let p = *path.last().unwrap();
            let d = ((to.0 - p.x).powi(2) + (to.1 - p.y).powi(2)).sqrt();
            if d < 3. { break }
            let miss = if part == 0 { 0.08 } else { 0. };
            let end = (to.0 + r.normal() * d * miss, to.1 + r.normal() * d * miss);
            let time = (0.1 + 0.12 * (d / width + 1.).log2()) * self.slow * r.log(1., 0.15);
            let bend = r.normal() * 0.06;
            let n = (time / STEP).ceil() as usize;
            for i in 1..=n {
                let u = i as f32 / n as f32;
                let s = u * u * u * (10. - 15. * u + 6. * u * u);
                let side = (u * std::f32::consts::PI).sin() * bend;
                let (dx, dy) = (end.0 - p.x, end.1 - p.y);
                path.push(Point { t: p.t + i as f32 * STEP, x: p.x + dx * s - dy * side, y: p.y + dy * s + dx * side });
            }
        }
    }
    fn rest(&self, r: &mut Rng, path: &mut Vec<Point>, time: f32) {
        let p = *path.last().unwrap();
        let (mut x, mut y) = (p.x, p.y);
        let still = r.next() < 0.6;
        for i in 1..=(time / STEP) as usize {
            if !still && r.next() < 0.1 { x += r.normal(); y += r.normal() }
            path.push(Point { t: p.t + i as f32 * STEP, x, y });
        }
    }
    pub fn visit(&self, r: &mut Rng) -> Episode {
        let links = Self::page(r);
        let mut path = vec![Point { t: 0., x: r.next() * 1280., y: r.next() * 900. }];
        for _ in 0..(r.next() * self.restless * 2.) as usize {
            if r.next() < self.reads_along {
                // Goes to something of interest, which often is a link, and thinks about it.
                let l = links[(r.next() * links.len() as f32) as usize % links.len()];
                let to = (l.x + l.w * r.next(), l.y + l.h * r.next());
                self.go(r, &mut path, to, l.h * 2.);
                let time = r.log(0.5, 0.8).min(6.);
                self.rest(r, &mut path, time);
            } else {
                let to = (r.next() * 1280., r.next() * 900.);
                self.go(r, &mut path, to, 150.);
                let time = r.log(1.5, 0.8).min(8.);
                self.rest(r, &mut path, time);
            }
        }
        let mut press = None;
        if r.next() < 0.6 {
            let i = (r.next() * links.len() as f32) as usize % links.len();
            let l = links[i];
            let to = (l.x + l.w * (0.5 + r.normal() * 0.15).clamp(0.05, 0.95), l.y + l.h * (0.5 + r.normal() * 0.15).clamp(0.1, 0.9));
            self.go(r, &mut path, to, l.w.min(l.h));
            let time = r.log(self.aim, 0.5).min(3.);
            self.rest(r, &mut path, time);
            let p = *path.last().unwrap();
            press = Some((p.t, 0));
        } else { let to = (r.next() * 1280., 0.); self.go(r, &mut path, to, 60.) }
        let mut e = Episode { links, path, press };
        // Links may lie over each other.
        if let Some((t, _)) = e.press { let p = *e.path.last().unwrap(); e.press = e.over(p.x, p.y).map(|i| (t, i)) }
        e
    }
}
impl Episode {
    pub fn over(&self, x: f32, y: f32) -> Option<usize> {
        self.links.iter().position(|l| x >= l.x && x < l.x + l.w && y >= l.y && y < l.y + l.h)
    }
    /// Tells for each moment over a link what the browser would know, and whether that link is
    /// pressed within two seconds.
    pub fn look(&self, mut each: impl FnMut(f32, usize, &Inputs, bool)) {
        let mut hand = Hand::new();
        let mut visits = vec![0; self.links.len()];
        let mut over = None;
        for (step, point) in self.path.iter().enumerate() {
            let time = f64::from(point.t);
            hand.moved(time, point.x, point.y);
            let now = self.over(point.x, point.y);
            if now != over {
                over = now;
                hand.over(time, now.is_some());
                now.iter().for_each(|link| visits[*link] += 1);
            }
            if let Some(link) = now.filter(|_| step >= 6)
                && let Some(inputs) = hand.look(time, visits[link])
            {
                let is_pressed = self.press.is_some_and(|(at, pressed)| pressed == link && at - point.t < 2.0);
                each(point.t, link, &inputs, is_pressed);
            }
        }
    }
}
