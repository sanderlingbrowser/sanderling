//! Fur: thousands of thin hairs on the surface, made once together with the triangles.
//!
//! Each hair is one narrow triangle, seen from both sides. It takes color and light from where
//! it grows, so that fur stays soft, and it makes the outline fluffy, which paint cannot do.

use crate::math::chance;
use crate::mesh::Mesh;
use crate::scene::Scene;

/// A limit for figures with fur on large surfaces.
const MOST_HAIRS: usize = 60_000;

/// Adds hairs to all triangles whose color has fur. `cell` is the size of the cells of the mesh.
pub(crate) fn grow(scene: &Scene, mesh: &mut Mesh, cell: f32) {
    let corners = std::mem::take(&mut mesh.corners);
    let mut hairs = Vec::new();
    let long = |t: &[u32; 3]| t.iter().map(|c| corners[*c as usize].fur).sum::<f32>() / 3.0;
    let size = |t: &[u32; 3]| {
        let [a, b, c] = t.map(|c| corners[c as usize].at);
        (b - a).cross(c - a).length() * 0.5
    };
    let furry: Vec<[u32; 3]> =
        mesh.triangles.iter().filter(|t| long(t) > 0.003).copied().collect();
    let surface: f32 = furry.iter().map(size).sum();
    if surface <= 0.0 {
        mesh.corners = corners;
        return;
    }
    // Finer pictures get finer hairs.
    let wide = cell * 0.62;
    let count = (surface / (wide * wide * 0.55)).min(MOST_HAIRS as f32);
    let each = surface / count;
    let mut owed = 0.0;
    let mut seed = 1u32;
    let mut luck = || {
        seed = seed.wrapping_add(1);
        chance(seed.wrapping_mul(0x9E37_79B1))
    };
    for t in furry {
        owed += size(&t) / each;
        let length = long(&t);
        while owed >= 1.0 {
            owed -= 1.0;
            let (mut u, mut v) = (luck(), luck());
            if u + v > 1.0 {
                (u, v) = (1.0 - u, 1.0 - v);
            }
            let [a, b, c] = t.map(|c| corners[c as usize]);
            let root = a.at * (1.0 - u - v) + b.at * u + c.at * v;
            let normal = (a.normal * (1.0 - u - v) + b.normal * u + c.normal * v).unit();
            let nearest = if u > 0.5 { b } else if v > 0.5 { c } else { a };
            let away = root - scene.parts[nearest.pulls[0].0 as usize].hair;
            let flow = (away - normal * away.dot(normal)).unit();
            let side = normal.cross(flow);
            let stray = (luck() - 0.5) * 0.7;
            let lift = 0.32 + 0.4 * luck();
            let way = (flow + normal * lift + side * stray).unit();
            let tip = root + way * (length * (0.65 + 0.7 * luck()));
            let half = (side - flow * stray).unit() * (wide * (0.5 + 0.35 * luck()));
            let tone = 0.86 + 0.3 * luck();
            let mut low = nearest;
            low.feathers = 0.0;
            low.gloss = 0.0;
            // Light gets in between hairs, also below a hat.
            low.open = nearest.open.max(0.3);
            low.lit = nearest.lit.max(0.12);
            low.color = nearest.color * (0.72 * tone);
            low.second = nearest.second * (0.72 * tone);
            low.normal = (normal + way * 0.15).unit();
            let mut high = low;
            high.color = nearest.color * (1.12 * tone);
            high.second = nearest.second * (1.12 * tone);
            high.normal = (normal + way * 0.45).unit();
            high.open = (low.open * 1.1).min(1.0);
            high.at = tip;
            let first = (corners.len() + hairs.len()) as u32;
            // A little under the surface, so that no gap shows.
            low.at = root - normal * (length * 0.06) + half;
            hairs.push(low);
            low.at = low.at - half * 2.0;
            hairs.push(low);
            hairs.push(high);
            mesh.strands.push(([first, first + 1, first + 2], 1.0));
            mesh.triangles.push([first, first + 1, first + 2]);
            mesh.triangles.push([first + 1, first, first + 2]);
        }
    }
    mesh.corners = corners;
    mesh.corners.append(&mut hairs);
}
