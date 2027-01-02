//! Figures that come as finished triangles with colors, from a model that saw a picture.
//!
//! Nobody tells where their arms and legs are. So the whole thing looks around, and its upper
//! part bends a little after it, like something soft.

use crate::draw::Sculpture;
use crate::math::{V3, v3};
use crate::mesh::{Corner, Mesh};
use crate::scene::Scene;

const MOVES: &str = "
color plain #ffffff
part body at 0 0 0
  ball 0 .5 0 size .5 color plain
part top on body at 0 .42 0
animate body
  move follow 30
  move breathe .012 every 3.1
  move rest swing y 13 every 6.3
  move run hold x 9
  move run bob y .05 every .19
  move run swing z 5 every .38
  move nap hold z 9
  move nap breathe .022 every 4.2
  move look swing y 30 every 3.4
  move nudge dip x 14 every 1.2 for .5
  move cheer hop y .2 every .62 for .31
  move cheer swing y 18 every 1.24
animate top
  move rest swing z 3 every 3.7
  move rest dip x 9 every 7 for 1.1
  move run hold x -5
  move nap hold x 13
  move look dip z 12 every 3.1 for 1.2
  move nudge dip x 12 every 1.2 for .5
  move cheer swing z 9 every .62
";

/// Most corners that are taken, so that no file can fill the memory.
pub const MOST_CORNERS: usize = 200_000;

impl Sculpture {
    /// Right is +x, up is +y, and +z looks at us. Colors are as on the screen, 0 to 1. Triangles
    /// turn counterclockwise when seen from outside. Nothing if the data makes no sense.
    pub fn cast(at: &[[f32; 3]], colors: &[[f32; 3]], triangles: &[[u32; 3]]) -> Option<Self> {
        Sculpture::cast_seen(at, colors, triangles, &vec![[0.0; 3]; at.len()], Vec::new())
    }

    /// Like [`Sculpture::cast`], with the picture that the figure was made from: a square of RGB,
    /// and for each corner where it is in there (0 to 1) and how much to take its color from it.
    pub fn cast_seen(
        at: &[[f32; 3]],
        colors: &[[f32; 3]],
        triangles: &[[u32; 3]],
        seen: &[[f32; 3]],
        photo: Vec<[u8; 3]>,
    ) -> Option<Self> {
        let side = photo.len().isqrt();
        if seen.len() != at.len() || side * side != photo.len() || side > 2048 {
            return None;
        }
        if seen.iter().flatten().any(|v| !v.is_finite()) {
            return None;
        }
        let n = at.len();
        if n < 4 || n > MOST_CORNERS || colors.len() != n || triangles.len() > MOST_CORNERS * 3 {
            return None;
        }
        if at.iter().chain(colors).flatten().any(|v| !v.is_finite() || v.abs() > 1000.0) {
            return None;
        }
        if triangles.iter().flatten().any(|i| *i as usize >= n) {
            return None;
        }
        let triangles = whole(n, triangles);
        let mut at: Vec<V3> = at.iter().map(|p| v3(p[0], p[1], p[2])).collect();
        smooth(&mut at, &triangles);
        let mut used = vec![false; n];
        triangles.iter().flatten().for_each(|i| used[*i as usize] = true);
        let (mut low, mut high) = (V3::all(f32::MAX), V3::all(-f32::MAX));
        for (p, _) in at.iter().zip(&used).filter(|(_, used)| **used) {
            low = low.min(*p);
            high = high.max(*p);
        }
        let size = (high - low).largest();
        if size.is_nan() || size <= 1e-6 {
            return None;
        }
        // One high or wide, standing at 0.
        let foot = v3((low.x + high.x) * 0.5, low.y, (low.z + high.z) * 0.5);
        at.iter_mut().for_each(|p| *p = (*p - foot) * (1.0 / size));
        let high = (high.y - low.y) / size;
        let mut normals = vec![V3::default(); n];
        for t in &triangles {
            let [a, b, c] = t.map(|i| at[i as usize]);
            let normal = (b - a).cross(c - a);
            t.iter().for_each(|i| normals[*i as usize] = normals[*i as usize] + normal);
        }
        let mut scene = Scene::parse(MOVES).map_err(|e| eprintln!("{e}")).ok()?;
        scene.parts[1].joint = v3(0.0, high * 0.42, 0.0);
        scene.target = v3(0.0, high * 0.5, 0.0);
        scene.lens = 24.0;
        scene.eye = scene.target + v3(0.0, 0.16, 1.0).unit() * 3.1;
        let corners = at
            .iter()
            .zip(&normals)
            .zip(colors)
            .zip(seen)
            .map(|(((at, normal), c), seen)| {
                let up = ((at.y / high - 0.25) / 0.45).clamp(0.0, 1.0);
                let up = up * up * (3.0 - 2.0 * up);
                Corner {
                    at: *at,
                    normal: normal.unit(),
                    color: v3(c[0], c[1], c[2]).max(V3::default()),
                    second: v3(seen[0], seen[1], if side > 1 { seen[2].clamp(0.0, 1.0) } else { 0.0 }),
                    open: 1.0,
                    lit: 1.0,
                    pulls: [(0, 1.0 - up), (1, up), (0, 0.0)],
                    ..Corner::default()
                }
            })
            .collect();
        Some(Sculpture::of(scene, Mesh { corners, triangles, strands: Vec::new() }, photo))
    }
}

/// Leaves out crumbs that hang in the air.
fn whole(corners: usize, triangles: &[[u32; 3]]) -> Vec<[u32; 3]> {
    let mut root: Vec<u32> = (0..corners as u32).collect();
    fn find(root: &mut [u32], mut i: u32) -> u32 {
        while root[i as usize] != i {
            root[i as usize] = root[root[i as usize] as usize];
            i = root[i as usize];
        }
        i
    }
    for t in triangles {
        let a = find(&mut root, t[0]);
        for i in &t[1..] {
            let b = find(&mut root, *i);
            root[b as usize] = a;
        }
    }
    let mut count = vec![0usize; corners];
    for t in triangles {
        count[find(&mut root, t[0]) as usize] += 1;
    }
    let most = count.iter().copied().max().unwrap_or(0);
    triangles
        .iter()
        .filter(|t| count[find(&mut root, t[0]) as usize] * 50 >= most)
        .copied()
        .collect()
}

/// Takes the steps of the grid away without making the figure thinner.
fn smooth(at: &mut [V3], triangles: &[[u32; 3]]) {
    let mut sum = vec![(V3::default(), 0.0f32); at.len()];
    for step in [0.5, -0.53, 0.5, -0.53] {
        sum.fill((V3::default(), 0.0));
        for t in triangles {
            for k in 0..3 {
                let (a, b) = (t[k] as usize, t[(k + 1) % 3] as usize);
                sum[a] = (sum[a].0 + at[b], sum[a].1 + 1.0);
                sum[b] = (sum[b].0 + at[a], sum[b].1 + 1.0);
            }
        }
        for (p, (s, n)) in at.iter_mut().zip(&sum).filter(|(_, s)| s.1 > 0.0) {
            *p = *p + (*s * (1.0 / n) - *p) * step;
        }
    }
}
