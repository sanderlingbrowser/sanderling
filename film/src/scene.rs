//! What a picture is made of. Metres, y up, right-handed.

use crate::math::{V3, v3};

/// How light treats a surface.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// Wood, stone, cloth, metal, leaves and feathers.
    Solid,
    /// Light goes in and wanders: skin, wax, petals, snow, foam. The mesh has to be closed.
    Wax,
    /// Water and thick glass. The mesh has to be closed, or a surface of water.
    Clear,
    /// A thin clear skin: the front of an eye, a bubble, a window.
    Pane,
}

#[derive(Clone, Copy, Debug)]
pub struct Surface {
    pub kind: Kind,
    /// Times the color of the mesh and of the thing. Linear light, not screen values.
    pub color: V3,
    /// 0 is a mirror, 1 is chalk.
    pub rough: f32,
    pub metal: f32,
    /// A clear layer on top: lacquer, wetness, wax on leaves.
    pub coat: f32,
    pub coat_rough: f32,
    /// How bright the plain reflection is. 1 is usual, 0 has none.
    pub shine: f32,
    /// For thin solids, how much light goes through to the other side, colored by `deep`.
    pub through: f32,
    /// Solid: the color of light that came through. Wax: how far light gets, in metres, for red,
    /// green and blue. Clear: what a metre of it takes away.
    pub deep: V3,
    /// Small roughness that the mesh does not have, and its size in metres.
    pub bump: f32,
    pub bump_size: f32,
    /// Uneven color, in spots of about three times `bump_size`.
    pub mottle: f32,
    /// How much a thing uses the way of what it grows on, as feathers and grass do.
    pub soft: f32,
    pub glow: V3,
}

impl Default for Surface {
    fn default() -> Surface {
        Surface {
            kind: Kind::Solid,
            color: V3::ONE,
            rough: 0.6,
            metal: 0.0,
            coat: 0.0,
            coat_rough: 0.05,
            shine: 1.0,
            through: 0.0,
            deep: V3::ONE,
            bump: 0.0,
            bump_size: 0.01,
            mottle: 0.0,
            soft: 0.0,
            glow: V3::ZERO,
        }
    }
}

/// Triangles in their own space. Corners that share a point and a normal can be shared.
#[derive(Clone, Debug, Default)]
pub struct Mesh {
    pub at: Vec<V3>,
    pub normal: Vec<V3>,
    /// Linear, from 0 to 1.
    pub color: Vec<V3>,
    pub triangles: Vec<[u32; 3]>,
    /// For each triangle a place in [`Scene::surfaces`]. Empty means 0 for all.
    pub surface: Vec<u16>,
}

/// One thing in the scene: a mesh, put somewhere.
#[derive(Clone, Copy, Debug)]
pub struct Thing {
    pub mesh: u32,
    /// Where the mesh's x, y and z point, with their sizes, and where its middle goes.
    pub x: V3,
    pub y: V3,
    pub z: V3,
    pub at: V3,
    pub tint: V3,
    /// The normal of what it grows on, for [`Surface::soft`]. Zero if there is none.
    pub soft: V3,
    /// Instead of the mesh's own surfaces.
    pub surface: Option<u16>,
}

impl Thing {
    pub fn new(mesh: u32) -> Thing {
        Thing {
            mesh,
            x: v3(1.0, 0.0, 0.0),
            y: v3(0.0, 1.0, 0.0),
            z: v3(0.0, 0.0, 1.0),
            at: V3::ZERO,
            tint: V3::ONE,
            soft: V3::ZERO,
            surface: None,
        }
    }
    pub fn at(mut self, at: V3) -> Thing {
        self.at = at;
        self
    }
    pub fn tint(mut self, tint: V3) -> Thing {
        self.tint = tint;
        self
    }
    pub fn surface(mut self, surface: u16) -> Thing {
        self.surface = Some(surface);
        self
    }
    pub fn size(mut self, by: f32) -> Thing {
        (self.x, self.y, self.z) = (self.x * by, self.y * by, self.z * by);
        self
    }
    /// The mesh's z goes along `ahead`, its y as near to `up` as it can.
    pub fn facing(mut self, ahead: V3, up: V3) -> Thing {
        let z = ahead.unit();
        let x = up.cross(z);
        let x = if x.length() < 1e-5 {
            v3(1.0, 0.0, 0.0).beside(z).unit()
        } else {
            x.unit()
        };
        let (a, b, c) = (self.x.length(), self.y.length(), self.z.length());
        self.x = x * a;
        self.y = z.cross(x) * b;
        self.z = z * c;
        self
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Sky {
    /// Toward the sun or moon.
    pub sun: V3,
    /// Its light on a surface that faces it. Zero switches it off.
    pub sun_color: V3,
    /// Half its width in radians. Larger is softer; the real sun has 0.0047.
    pub sun_spread: f32,
    pub high: V3,
    pub low: V3,
    /// What is below the horizon where there is no ground.
    pub ground: V3,
    /// Light of the air around the sun.
    pub glow: f32,
    /// From 0 to 1.
    pub clouds: f32,
    pub cloud: V3,
    pub cloud_seed: f32,
    pub stars: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct Mist {
    /// Per metre at the height `base`. Zero has none.
    pub dense: f32,
    pub color: V3,
    /// How fast it gets thinner, per metre of height.
    pub fall: f32,
    pub base: f32,
    /// How much it sends light straight on, 0 to 0.95. High makes it glow toward the sun.
    pub ahead: f32,
}

/// A glowing ball, such as a studio lamp. `color` is its brightness.
#[derive(Clone, Copy, Debug)]
pub struct Lamp {
    pub at: V3,
    pub wide: f32,
    pub color: V3,
}

/// A camera with a picture of 36 millimetres' width.
#[derive(Clone, Copy, Debug)]
pub struct Camera {
    pub eye: V3,
    pub look_at: V3,
    /// Focal length in millimetres: 24 is wide, 50 natural, 100 for portraits.
    pub lens: f32,
    /// Distance to what is sharp, in metres.
    pub focus: f32,
    /// How wide the lens is open: 1.4 blurs most, 16 almost nothing.
    pub stop: f32,
    /// The lens is this much larger than it would be, as if the scene were smaller.
    pub blur: f32,
    /// In radians.
    pub roll: f32,
}

/// The color of the finished picture.
#[derive(Clone, Copy, Debug)]
pub struct Grade {
    /// In stops.
    pub exposure: f32,
    /// What white becomes, before the film curve.
    pub balance: V3,
    pub contrast: f32,
    pub color: f32,
    /// Added to the dark and to the bright parts.
    pub shadows: V3,
    pub highlights: V3,
    /// Light that spills over in the lens.
    pub bloom: f32,
    pub vignette: f32,
    pub grain: f32,
}

impl Default for Grade {
    fn default() -> Grade {
        Grade {
            exposure: 0.0,
            balance: V3::ONE,
            contrast: 1.0,
            color: 1.0,
            shadows: V3::ZERO,
            highlights: V3::ZERO,
            bloom: 0.06,
            vignette: 0.25,
            grain: 0.0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Scene {
    pub meshes: Vec<Mesh>,
    pub things: Vec<Thing>,
    pub surfaces: Vec<Surface>,
    pub lamps: Vec<Lamp>,
    pub sky: Sky,
    pub mist: Mist,
    pub camera: Camera,
    pub grade: Grade,
}

impl Default for Scene {
    fn default() -> Scene {
        Scene {
            meshes: Vec::new(),
            things: Vec::new(),
            surfaces: vec![Surface::default()],
            lamps: Vec::new(),
            sky: Sky {
                sun: v3(0.5, 0.6, 0.6).unit(),
                sun_color: v3(3.0, 2.8, 2.5),
                sun_spread: 0.02,
                high: v3(0.25, 0.42, 0.75),
                low: v3(0.75, 0.82, 0.9),
                ground: v3(0.3, 0.27, 0.24),
                glow: 0.3,
                clouds: 0.0,
                cloud: V3::ONE,
                cloud_seed: 0.0,
                stars: 0.0,
            },
            mist: Mist {
                dense: 0.0,
                color: V3::ONE,
                fall: 0.1,
                base: 0.0,
                ahead: 0.6,
            },
            camera: Camera {
                eye: v3(0.0, 1.0, 4.0),
                look_at: V3::ZERO,
                lens: 50.0,
                focus: 4.0,
                stop: 4.0,
                blur: 1.0,
                roll: 0.0,
            },
            grade: Grade::default(),
        }
    }
}

impl Scene {
    pub fn mesh(&mut self, mesh: Mesh) -> u32 {
        self.meshes.push(mesh);
        self.meshes.len() as u32 - 1
    }
    pub fn surface(&mut self, surface: Surface) -> u16 {
        self.surfaces.push(surface);
        (self.surfaces.len() - 1) as u16
    }
    pub fn add(&mut self, thing: Thing) {
        self.things.push(thing);
    }
}

impl Mesh {
    pub fn corner(&mut self, at: V3, normal: V3, color: V3) -> u32 {
        self.at.push(at);
        self.normal.push(normal);
        self.color.push(color);
        self.at.len() as u32 - 1
    }
    /// Gives all triangles from `first` on this surface.
    pub fn paint(&mut self, first: usize, surface: u16) {
        self.surface.resize(first, 0);
        self.surface.resize(self.triangles.len(), surface);
    }
    /// Adds another mesh to this one.
    pub fn join(&mut self, other: &Mesh) {
        let by = self.at.len() as u32;
        let first = self.triangles.len();
        self.at.extend(&other.at);
        self.normal.extend(&other.normal);
        self.color.extend(&other.color);
        self.triangles
            .extend(other.triangles.iter().map(|t| t.map(|c| c + by)));
        if !self.surface.is_empty() || !other.surface.is_empty() {
            self.surface.resize(first, 0);
            self.surface.extend(&other.surface);
            self.surface.resize(self.triangles.len(), 0);
        }
    }
    /// Works the normals out from the triangles.
    pub fn smooth(&mut self) {
        self.normal = vec![V3::ZERO; self.at.len()];
        for t in &self.triangles {
            let [a, b, c] = t.map(|i| self.at[i as usize]);
            let n = (b - a).cross(c - a);
            t.iter().for_each(|i| self.normal[*i as usize] += n);
        }
        self.normal.iter_mut().for_each(|n| *n = n.unit());
    }
}
