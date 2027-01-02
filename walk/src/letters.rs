//! What is painted on walls and boards: the letters of sign painters, drawn from a few strokes each.

/// A picture of one advertisement or of four signs, one below the other.
pub const WIDE: usize = 512;
pub const HIGH: usize = 256;
/// How many signs share a picture.
pub const ROWS: usize = 4;
const MOST: usize = 120;

/// All texts of a town, and where each one is.
#[derive(Clone, Debug, Default)]
pub struct Texts {
    signs: Vec<String>,
    adverts: Vec<String>,
}

impl Texts {
    pub fn sign(&mut self, text: &str) {
        if self.signs.len() < MOST && !self.signs.iter().any(|one| one == text) {
            self.signs.push(text.to_string());
        }
    }

    pub fn advert(&mut self, text: &str) {
        if self.adverts.len() < MOST && !self.adverts.iter().any(|one| one == text) {
            self.adverts.push(text.to_string());
        }
    }

    pub fn find_sign(&self, text: &str) -> Option<u8> {
        self.signs
            .iter()
            .position(|one| one == text)
            .map(|n| n as u8)
    }

    pub fn find_advert(&self, text: &str) -> Option<u8> {
        self.adverts
            .iter()
            .position(|one| one == text)
            .map(|n| n as u8)
    }

    pub fn adverts(&self) -> usize {
        self.adverts.len()
    }

    /// The number of the picture with the first sign. Advertisements come before.
    pub fn first(&self) -> usize {
        self.adverts.len()
    }

    /// How much paint is where, 0 to 255, one picture after the other. There is always one.
    pub fn pictures(&self) -> Vec<u8> {
        let mut all = Vec::new();
        for (n, text) in self.adverts.iter().enumerate() {
            let mut picture = vec![0; WIDE * HIGH];
            advert(&mut picture, text, n);
            all.extend(picture);
        }
        for (n, four) in self.signs.chunks(ROWS).enumerate() {
            let mut picture = vec![0; WIDE * HIGH];
            let high = HIGH / ROWS;
            for (row, text) in four.iter().enumerate() {
                let style = (n * ROWS + row) % 3;
                let area = Area {
                    left: 10.,
                    top: (row * high) as f32 + 9.,
                    wide: WIDE as f32 - 20.,
                    high: high as f32 - 18.,
                };
                line(&mut picture, text, area, style);
            }
            all.extend(picture);
        }
        if all.is_empty() {
            all = vec![0; WIDE * HIGH];
        }
        all
    }
}

#[derive(Clone, Copy)]
struct Area {
    left: f32,
    top: f32,
    wide: f32,
    high: f32,
}

/// Lines divided by `/`, each as wide as the wall, so that short ones are large.
fn advert(picture: &mut [u8], text: &str, n: usize) {
    let lines: Vec<&str> = text
        .split('/')
        .map(str::trim)
        .filter(|one| !one.is_empty())
        .collect();
    let (wide, high) = (WIDE as f32, HIGH as f32);
    let edge = 9.;
    for (from, to) in [(edge, edge + 5.), (edge + 9., edge + 11.)] {
        frame(picture, from, to);
    }
    if lines.is_empty() {
        return;
    }
    let room = high - 2. * (edge + 20.);
    let want: Vec<f32> = lines
        .iter()
        .map(|text| (wide - 70.) / length(text).max(1.) * 6.)
        .map(|high| high.clamp(17., room * 0.55))
        .collect();
    let gaps = 9. * (lines.len() - 1) as f32;
    let fit = ((room - gaps) / want.iter().sum::<f32>()).min(1.);
    let used: f32 = want.iter().sum::<f32>() * fit + gaps;
    let mut top = (high - used) / 2.;
    for (row, (text, want)) in lines.iter().zip(&want).enumerate() {
        let area = Area {
            left: 32.,
            top,
            wide: wide - 64.,
            high: want * fit,
        };
        line(picture, text, area, (n + row) % 3);
        top += want * fit + 9.;
    }
}

fn frame(picture: &mut [u8], from: f32, to: f32) {
    for y in 0..HIGH {
        for x in 0..WIDE {
            let edge = x.min(y).min(WIDE - 1 - x).min(HIGH - 1 - y) as f32;
            if (from..to).contains(&edge) {
                picture[y * WIDE + x] = 255;
            }
        }
    }
}

/// How wide a text is, in units of which a letter is 6 high.
fn length(text: &str) -> f32 {
    let wide = |c: char| strokes(c).0 + 1.9;
    text.chars().map(wide).sum::<f32>() - 1.9
}

/// One line in the middle of its area. Style 0 has plain letters, 1 heavy ones, 2 ones with feet.
fn line(picture: &mut [u8], text: &str, area: Area, style: usize) {
    let long = length(text);
    if long <= 0. {
        return;
    }
    // A short word gets wider letters, as far as they stay good to read.
    let up = (area.high / 7.).min(area.wide / long / 0.55);
    let across = (area.wide / (long + 1.2)).min(up * 1.5);
    let thick = [0.52, 0.72, 0.5][style % 3];
    let mut left = area.left + (area.wide - long * across) / 2.;
    let top = area.top + (area.high - 6. * up) / 2.;
    for c in text.chars() {
        let (wide, lines) = strokes(c);
        let mut all: Vec<[f32; 4]> = lines.to_vec();
        if style % 3 == 2 {
            feet(&lines, &mut all);
        }
        let from = (left - across) as i32;
        let to = (left + (wide + 1.) * across) as i32 + 1;
        for y in (top - up) as i32..(top + 7. * up) as i32 + 1 {
            for x in from..to {
                if x < 0 || y < 0 || x >= WIDE as i32 || y >= HIGH as i32 {
                    continue;
                }
                let at = [
                    (x as f32 + 0.5 - left) / across,
                    (y as f32 + 0.5 - top) / up,
                ];
                let far = all.iter().map(|one| off(at, one)).fold(f32::MAX, f32::min);
                let paint = ((thick - far) * up.min(across) + 0.5).clamp(0., 1.);
                let spot = &mut picture[y as usize * WIDE + x as usize];
                *spot = (*spot).max((paint * 255.) as u8);
            }
        }
        left += (wide + 1.9) * across;
    }
}

/// How far a place is from a stroke, whose ends are square.
fn off(at: [f32; 2], stroke: &[f32; 4]) -> f32 {
    let [x0, y0, x1, y1] = *stroke;
    let (dx, dy) = (x1 - x0, y1 - y0);
    let long = (dx * dx + dy * dy).sqrt();
    let (x, y) = (at[0] - x0, at[1] - y0);
    if long < 0.01 {
        // A full stop.
        return x.abs().max(y.abs());
    }
    let along = (x * dx + y * dy) / long;
    let side = (x * dy - y * dx).abs() / long;
    side.max(-along).max(along - long)
}

/// Short bars at the free ends of upright strokes.
fn feet(lines: &[[f32; 4]], all: &mut Vec<[f32; 4]>) {
    for stroke in lines {
        for (x, y) in [(stroke[0], stroke[1]), (stroke[2], stroke[3])] {
            let touching = lines
                .iter()
                .filter(|one| {
                    let near = |a: f32, b: f32| (a - x).abs() + (b - y).abs() < 0.1;
                    near(one[0], one[1]) || near(one[2], one[3])
                })
                .count();
            if touching == 1 && (y < 0.1 || y > 5.9) && (stroke[1] - stroke[3]).abs() > 1. {
                all.push([x - 0.75, y, x + 0.75, y]);
            }
        }
    }
}

/// A letter as strokes on a grid that is 6 high, its top at 0, and how wide it is. Corners are cut,
/// as on the boards of that time.
fn strokes(c: char) -> (f32, Vec<[f32; 4]>) {
    // Each letter of a path is a point: the column a to e, then the row 0 to 6.
    let (wide, paths) = match c.to_ascii_uppercase() {
        'A' => (4., "a6a2c0e2e6 a4e4"),
        'B' => (4., "a6a0d0e1e2d3a3 d3e4e5d6a6"),
        'C' => (4., "e1d0b0a1a5b6d6e5"),
        'D' => (4., "a6a0c0e2e4c6a6"),
        'E' => (4., "e0a0a6e6 a3d3"),
        'F' => (4., "e0a0a6 a3d3"),
        'G' => (4., "e1d0b0a1a5b6d6e5e3c3"),
        'H' => (4., "a0a6 e0e6 a3e3"),
        'I' => (0., "a0a6"),
        'J' => (3., "d0d5c6b6a5"),
        'K' => (4., "a0a6 e0a4 b3e6"),
        'L' => (3.6, "a0a6e6"),
        'M' => (4., "a6a0c3e0e6"),
        'N' => (4., "a6a0e6e0"),
        'O' => (4., "b0d0e1e5d6b6a5a1b0"),
        'P' => (4., "a6a0d0e1e2d3a3"),
        'Q' => (4., "b0d0e1e5d6b6a5a1b0 c4e6"),
        'R' => (4., "a6a0d0e1e2d3a3 c3e6"),
        'S' => (4., "e1d0b0a1a2b3d3e4e5d6b6a5"),
        'T' => (4., "a0e0 c0c6"),
        'U' => (4., "a0a5b6d6e5e0"),
        'V' => (4., "a0c6e0"),
        'W' => (5., "a0b6c2d6e0"),
        'X' => (4., "a0e6 e0a6"),
        'Y' => (4., "a0c3e0 c3c6"),
        'Z' => (4., "a0e0a6e6"),
        '0' => (4., "b0d0e1e5d6b6a5a1b0"),
        '1' => (2., "a1c0c6"),
        '2' => (4., "a1b0d0e1e2a6e6"),
        '3' => (4., "a1b0d0e1e2d3b3 d3e4e5d6b6a5"),
        '4' => (4., "d6d0a4e4"),
        '5' => (4., "e0a0a2d2e3e5d6b6a5"),
        '6' => (4., "e1d0b0a1a5b6d6e5e4d3a3"),
        '7' => (4., "a0e0b6"),
        '8' => (4., "b0d0e1e2d3b3a2a1b0 b3a4a5b6d6e5e4d3"),
        '9' => (4., "a5b6d6e5e1d0b0a1a2b3e3"),
        '&' => (4., "e6b2b1c0d1d2a4a5b6d6e4"),
        '-' => (2.4, "a3e3"),
        '.' | ',' => (0., "a6a6"),
        '\'' => (0., "a0a1"),
        '!' => (0., "a0a4 a6a6"),
        '$' => (4., "e1d0b0a1a2b3d3e4e5d6b6a5 c0c6"),
        _ => (1.6, ""),
    };
    let mut lines = Vec::new();
    for path in paths.split_whitespace() {
        let points: Vec<[f32; 2]> = path
            .as_bytes()
            .as_chunks::<2>()
            .0
            .iter()
            .map(|[x, y]| [(x - b'a') as f32 / 4. * wide, (y - b'0') as f32])
            .collect();
        lines.extend(
            points
                .windows(2)
                .map(|p| [p[0][0], p[0][1], p[1][0], p[1][1]]),
        );
    }
    // The J has no last column.
    if c.eq_ignore_ascii_case(&'j') {
        for one in &mut lines {
            one[0] *= 4. / 3.;
            one[2] *= 4. / 3.;
        }
    }
    (wide, lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_stop_is_a_dot() {
        assert!(off([0.2, 6.2], &[0., 6., 0., 6.]) < 0.3);
        assert!(off([0., 2.], &[0., 6., 0., 6.]) > 3.);
    }

    #[test]
    fn each_text_has_its_place() {
        let mut texts = Texts::default();
        assert_eq!(texts.pictures().len(), WIDE * HIGH);
        for n in 0..5 {
            texts.sign(&format!("SHOP {n}"));
            texts.sign("SHOP 0");
        }
        texts.advert("TRY/KELP & CO'S/FINE BISCUITS - 5 CENTS!");
        assert_eq!(texts.find_sign("SHOP 4"), Some(4));
        assert_eq!(texts.find_sign("BANK"), None);
        assert_eq!(texts.first(), 1);
        // One advertisement, and two pictures with four signs each.
        let all = texts.pictures();
        assert_eq!(all.len(), WIDE * HIGH * 3);
        for picture in all.chunks(WIDE * HIGH) {
            let paint = picture.iter().filter(|&&one| one > 128).count();
            assert!((800..WIDE * HIGH / 2).contains(&paint), "{paint}");
        }
    }
}
