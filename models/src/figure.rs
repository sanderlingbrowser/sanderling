//! A figure in one piece with a color for each corner, such as a small model makes that has only
//! learned how things look. It has no parts and says nothing about what is inside.

use crate::build::{About, Built, BuiltPart, Error, short, wrong};
use crate::mesh::{Mesh, add, cross, length, scale, sub, unit};

/// What the makers of figures keep to as well.
const MOST_CORNERS: usize = 200_000;

/// Checks a figure and fits it to the same space as the models. Up is +y, +z looks at us, and the
/// colors are as on the screen, 0 to 1.
pub fn figure(
    title: &str,
    places: &[[f32; 3]],
    colors: &[[f32; 3]],
    triangles: &[[u32; 3]],
) -> Result<Built, Error> {
    let count = places.len();
    if count > MOST_CORNERS || triangles.len() > MOST_CORNERS * 3 {
        return wrong("the figure is too large");
    }
    if triangles.is_empty() || colors.len() != count {
        return wrong("the figure is not complete");
    }
    if (places.iter().chain(colors).flatten()).any(|number| !(-1000. ..=1000.).contains(number)) {
        return wrong("a number is too large");
    }
    if (triangles.iter().flatten()).any(|corner| *corner as usize >= count) {
        return wrong("a corner is missing");
    }
    let bound = |pick: fn(f32, f32) -> f32| {
        let all = places.iter().copied();
        all.reduce(|a, b| [0, 1, 2].map(|axis| pick(a[axis], b[axis])))
            .unwrap_or_default()
    };
    let middle = scale(add(bound(f32::min), bound(f32::max)), 0.5);
    let sizes = places.iter().map(|place| length(sub(*place, middle)));
    let farthest = sizes.fold(0., f32::max);
    if farthest < 1e-4 {
        return wrong("the figure has no size");
    }
    let places: Vec<_> = (places.iter())
        .map(|place| scale(sub(*place, middle), 1. / farthest))
        .collect();
    // Larger triangles count for more, as their cross product is longer.
    let mut normals = vec![[0f32; 3]; count];
    for triangle in triangles {
        let [a, b, c] = triangle.map(|corner| places[corner as usize]);
        let side = cross(sub(b, a), sub(c, a));
        for corner in triangle {
            let normal = &mut normals[*corner as usize];
            *normal = add(*normal, side);
        }
    }
    let vertices = places.iter().zip(normals).map(|([x, y, z], normal)| {
        let [nx, ny, nz] = unit(normal);
        [*x, *y, *z, nx, ny, nz]
    });
    let mut mesh = Mesh::default();
    mesh.vertices.extend(vertices);
    mesh.triangles.extend(triangles);
    let byte = |number: f32| (number.clamp(0., 1.) * 255.).round() as u8;
    let paint = colors.iter().map(|color| {
        let [red, green, blue] = color.map(byte);
        [red, green, blue, 255]
    });
    let whole = BuiltPart {
        color: [1.; 3],
        finish: "plastic",
        count: triangles.len() * 3,
        ..BuiltPart::default()
    };
    Ok(Built {
        about: About {
            title: short(title, 80),
            about: String::new(),
            simplified: String::new(),
            parts: vec![whole],
            is_figure: true,
        },
        mesh,
        paint: paint.collect(),
    })
}
