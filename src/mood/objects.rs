//! Things from short descriptions, see the crate `sculpt`, for the traced scene.

use sanderling_film::{Lamp, Mesh, Scene, Surface, Thing, V3, v3};
use sanderling_sculpt::{Pose, Scene as Text, Sculpture, Surface as Of};

/// One that stands close to the eyes.
#[derive(Debug, PartialEq)]
pub struct Object {
    pub text: &'static str,
    /// To the right as it is seen, and away, in metres.
    pub place: [f32; 2],
    /// Around itself, in degrees. 0 shows its front.
    pub turn: f32,
    pub size: f32,
    /// How deep it stands in the snow, or lies in the water.
    pub sinks: f32,
    /// How high the eyes are.
    pub eyes: f32,
    /// Around it the ground is level for so many metres.
    pub level: f32,
    pub floats: bool,
}

const PLAIN: Object = Object { text: "", place: [0.8, 4.0], turn: 30.0, size: 1.0, sinks: 0.0, eyes: 1.25, level: 2.5, floats: false };

macro_rules! text {
    ($name:literal) => {
        include_str!(concat!("../../sculpt/scenes/things/", $name, ".txt"))
    };
}

pub static SLED: Object = Object { text: text!("sled"), place: [0.85, 4.6], turn: -34.0, size: 1.35, sinks: 0.03, ..PLAIN };
pub static SNOWMAN: Object = Object { text: text!("snowman"), place: [1.4, 5.7], turn: 14.0, ..PLAIN };
pub static SKIS: Object = Object { text: text!("skis"), place: [1.5, 6.0], turn: 12.0, ..PLAIN };
pub static TENT: Object = Object { text: text!("tent"), place: [1.5, 7.2], turn: -25.0, eyes: 1.45, level: 7.0, ..PLAIN };
pub static BOAT: Object = Object { text: text!("rowing-boat"), place: [1.7, 11.5], turn: 62.0, sinks: 0.14, eyes: 2.1, floats: true, ..PLAIN };
pub static KAYAK: Object = Object { text: text!("kayak"), place: [1.5, 11.0], turn: 66.0, sinks: 0.10, eyes: 2.1, floats: true, ..PLAIN };
pub static PICNIC: Object = Object { text: text!("picnic-basket"), place: [0.95, 4.5], turn: 24.0, sinks: -0.05, eyes: 1.35, ..PLAIN };
pub static BACKPACK: Object = Object { text: text!("backpack"), place: [0.95, 4.0], turn: 18.0, size: 1.1, ..PLAIN };
pub static HAY: Object = Object { text: text!("hay-bale"), place: [1.25, 4.9], turn: 24.0, ..PLAIN };
pub static SURFBOARD: Object = Object { text: text!("surfboard"), place: [1.6, 5.0], turn: 16.0, sinks: 0.14, ..PLAIN };

/// How fine the triangles are. More takes longer than anybody would wait.
const DETAIL: usize = 130;

/// Puts one there. `turned` is how far the eyes are turned from z.
pub fn put(scene: &mut Scene, object: &Object, at: V3, turned: f32) {
    if let Some(mesh) = make(scene, object.text) {
        let turn = object.turn.to_radians() + turned;
        let ahead = v3(-turn.sin(), 0.0, -turn.cos());
        scene.add(Thing::new(mesh).size(object.size).facing(ahead, V3::UP).at(at - V3::UP * object.sinks));
    }
}

/// A lantern for the night. It stands at `at`.
pub fn lantern(scene: &mut Scene, at: V3) {
    if let Some(mesh) = make(scene, text!("lantern")) {
        scene.add(Thing::new(mesh).at(at));
    }
    lamp(scene, at + V3::UP * 0.17, 0.026, 260.0);
}

/// The light of a flame.
pub fn lamp(scene: &mut Scene, at: V3, wide: f32, strong: f32) {
    scene.lamps.push(Lamp { at, wide, color: v3(1.0, 0.50, 0.16) * strong });
}

/// Makes one, with surfaces of its own in the scene. None if the description is no good.
fn make(scene: &mut Scene, text: &str) -> Option<u32> {
    let sculpture = Sculpture::new(Text::parse(text).ok()?, DETAIL);
    let posed = sculpture.posed(&Pose::default());
    let mut surfaces: Vec<(Of, bool, u16)> = Vec::new();
    let mut mesh = Mesh::default();
    let from = |v: sanderling_sculpt::V3| v3(v.x, v.y, v.z);
    for point in &posed.points {
        // What glows gives its own light.
        mesh.corner(from(point.at), from(point.normal).unit(), from(point.color));
    }
    for triangle in &posed.triangles {
        let point = &posed.points[triangle[0] as usize];
        let glows = point.glow > 0.5;
        let known = surfaces.iter().find(|(of, other, _)| *of == point.surface && *other == glows);
        let surface = match known {
            Some((_, _, surface)) => *surface,
            None => {
                let surface = scene.surface(surface(point.surface, glows, from(point.color)));
                surfaces.push((point.surface, glows, surface));
                surface
            }
        };
        mesh.triangles.push(*triangle);
        mesh.surface.push(surface);
    }
    Some(scene.mesh(mesh))
}

fn surface(of: Of, glows: bool, color: V3) -> Surface {
    let plain = Surface { rough: 0.7, shine: 0.6, ..Surface::default() };
    if glows {
        return Surface { glow: color * 9.0, ..plain };
    }
    match of {
        Of::Metal => Surface { rough: 0.33, metal: 0.9, bump: 0.08, bump_size: 0.03, mottle: 0.25, ..plain },
        Of::Wood => Surface { rough: 0.55, bump: 0.3, bump_size: 0.012, mottle: 0.25, ..plain },
        Of::Cloth => Surface { rough: 0.95, shine: 0.3, through: 0.35, bump: 0.2, bump_size: 0.006, ..plain },
        Of::Stone => Surface { rough: 0.85, bump: 0.5, bump_size: 0.02, mottle: 0.45, ..plain },
        Of::Leather => Surface { rough: 0.5, bump: 0.25, bump_size: 0.008, mottle: 0.2, ..plain },
        Of::Glass => Surface { rough: 0.05, shine: 2.0, ..plain },
        Of::Paint => Surface { rough: 0.35, shine: 1.0, ..plain },
        _ => plain,
    }
}
