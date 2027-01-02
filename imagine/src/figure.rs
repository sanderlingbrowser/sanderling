//! A finished figure, and how it is kept in a file.

use sanderling_sculpt::{Easel, Pose, Sculpture};

use crate::cut::{Cut, lay};
use crate::solid::Solid;

/// Right is +x, up is +y, +z looks at us.
#[derive(Clone, Debug, PartialEq)]
pub struct Figure {
    at: Vec<[f32; 3]>,
    colors: Vec<[f32; 3]>,
    /// Where it is in the photo, and how much of its color comes from there.
    seen: Vec<[f32; 3]>,
    triangles: Vec<[u32; 3]>,
    photo: Vec<[u8; 3]>,
}

const PHOTO: usize = 256;
const MARK: &[u8] = b"FIG\x01";

impl Figure {
    pub(crate) fn of(solid: Solid, cut: &Cut) -> Figure {
        let seen = lay(&solid, cut);
        let side = crate::picture::SIDE;
        let step = side / PHOTO;
        let photo = (0..PHOTO * PHOTO)
            .map(|i| {
                let (x, y) = (i % PHOTO * step, i / PHOTO * step);
                std::array::from_fn(|k| {
                    let sum: f32 = (0..step * step)
                        .map(|j| cut.picture[((y + j / step) * side + x + j % step) * 3 + k])
                        .sum();
                    (sum / (step * step) as f32 * 255.0 + 0.5) as u8
                })
            })
            .collect();
        Figure {
            at: solid.at.iter().map(|p| [p[1], p[2], p[0]]).collect(),
            colors: solid.colors,
            seen,
            triangles: solid.triangles,
            photo,
        }
    }

    /// Ready to be drawn and moved.
    pub fn sculpture(&self) -> Option<Sculpture> {
        Sculpture::cast_seen(
            &self.at,
            &self.colors,
            &self.triangles,
            &self.seen,
            self.photo.clone(),
        )
    }

    /// From the front, both sides and the back, as squares of RGB rows on light gray.
    pub(crate) fn sides(&self) -> Option<[Vec<f32>; 4]> {
        const SIDE: usize = 256;
        let sculpture = self.sculpture()?;
        let mut easel = Easel::default();
        let mut pixels = vec![0; SIDE * SIDE * 4];
        Some([0.0, 90.0, 180.0, 270.0].map(|heading| {
            let pose = Pose { heading, energy: 0.0, ..Pose::default() };
            sculpture.draw(&mut easel, &mut pixels, SIDE, SIDE, &pose);
            let color = |p: &[u8; 4], k: usize| (p[k] as f32 + 0.9 * (255 - p[3]) as f32) / 255.0;
            pixels.as_chunks::<4>().0.iter().flat_map(|p| [0, 1, 2].map(|k| color(p, k))).collect()
        }))
    }

    /// For a file: some hundred kilobytes.
    pub fn bytes(&self) -> Vec<u8> {
        let mut out = MARK.to_vec();
        for n in [self.at.len(), self.triangles.len(), self.photo.len()] {
            out.extend((n as u32).to_le_bytes());
        }
        let fine = |v: f32| ((v.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes();
        for p in &self.at {
            p.iter().for_each(|v| out.extend(fine(*v)));
        }
        for s in &self.seen {
            s[..2].iter().for_each(|v| out.extend(fine(*v)));
            out.push((s[2] * 255.0 + 0.5) as u8);
        }
        for c in &self.colors {
            out.extend(c.map(|v| (v * 255.0 + 0.5) as u8));
        }
        for t in &self.triangles {
            // Fewer than 65,536 corners is the rule.
            match self.at.len() <= 65_536 {
                true => t.iter().for_each(|i| out.extend((*i as u16).to_le_bytes())),
                false => t.iter().for_each(|i| out.extend(i.to_le_bytes())),
            }
        }
        out.extend(self.photo.as_flattened());
        out
    }

    /// Nothing if the file is broken.
    pub fn read(bytes: &[u8]) -> Option<Figure> {
        let mut rest = bytes.strip_prefix(MARK)?;
        let mut take = |n: usize| {
            let (part, more) = rest.split_at_checked(n)?;
            rest = more;
            Some(part)
        };
        let mut count = || Some(u32::from_le_bytes(take(4)?.try_into().ok()?) as usize);
        let (corners, triangles, photo) = (count()?, count()?, count()?);
        if corners > sanderling_sculpt::MOST_CORNERS || triangles > corners * 4 + 4 {
            return None;
        }
        if photo != 0 && photo != PHOTO * PHOTO {
            return None;
        }
        let fine = |b: &[u8]| i16::from_le_bytes([b[0], b[1]]) as f32 / 32767.0;
        let at = take(corners * 6)?.chunks(6).map(|c| [0, 2, 4].map(|i| fine(&c[i..]))).collect();
        let seen = take(corners * 5)?
            .chunks(5)
            .map(|c| [fine(c), fine(&c[2..]), c[4] as f32 / 255.0])
            .collect();
        let colors =
            take(corners * 3)?.chunks(3).map(|c| [0, 1, 2].map(|i| c[i] as f32 / 255.0)).collect();
        let triangles = match corners <= 65_536 {
            true => take(triangles * 6)?
                .chunks(6)
                .map(|t| [0, 2, 4].map(|i| u16::from_le_bytes([t[i], t[i + 1]]) as u32))
                .collect(),
            false => take(triangles * 12)?
                .chunks(12)
                .map(|t| [0, 4, 8].map(|i| u32::from_le_bytes(t[i..i + 4].try_into().unwrap())))
                .collect(),
        };
        let photo = take(photo * 3)?.as_chunks::<3>().0.to_vec();
        rest.is_empty().then_some(Figure { at, colors, seen, triangles, photo })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_brings_it_back() {
        let figure = Figure {
            at: vec![[0.0, 0.0, 0.0], [0.5, 0.0, 0.0], [0.0, 0.5, 0.0], [0.0, 0.0, 0.5]],
            colors: vec![[1.0, 0.0, 0.2]; 4],
            seen: vec![[0.5, 0.25, 1.0]; 4],
            triangles: vec![[0, 2, 1], [0, 1, 3], [0, 3, 2], [1, 2, 3]],
            photo: vec![[9, 8, 7]; PHOTO * PHOTO],
        };
        let bytes = figure.bytes();
        let back = Figure::read(&bytes).unwrap();
        assert_eq!(back.triangles, figure.triangles);
        assert!((back.at[1][0] - 0.5).abs() < 1e-4 && back.photo == figure.photo);
        assert!(back.sculpture().is_some());
        for cut in 0..120 {
            assert!(Figure::read(&bytes[..cut]).is_none());
        }
        // Broken numbers make no panic, whatever they are.
        for i in 0..bytes.len().min(140) {
            let mut wrong = bytes.clone();
            wrong[i] ^= 0xff;
            if let Some(figure) = Figure::read(&wrong) {
                let _ = figure.sculpture();
            }
        }
    }
}
