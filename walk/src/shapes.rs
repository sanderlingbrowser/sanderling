//! The meshes of the ground, of houses from afar, and of the pieces that near ones are made of.

use glam::Vec3;

pub struct Mesh {
    /// Numbers of each corner, as the shader takes them.
    pub corners: Vec<f32>,
    pub order: Vec<u16>,
}

/// One chunk of the ground: 32 by 32 steps in `parts` pieces, with a skirt that hides the gaps to
/// neighbours with other steps. A corner is x, z and whether it hangs down.
pub fn chunk(parts: u16) -> Mesh {
    let mut mesh = Mesh {
        corners: Vec::new(),
        order: Vec::new(),
    };
    let side = parts + 1;
    for z in 0..side {
        for x in 0..side {
            let at = |n: u16| n as f32 / parts as f32;
            mesh.corners.extend([at(x), at(z), 0.]);
        }
    }
    for z in 0..parts {
        for x in 0..parts {
            let a = z * side + x;
            mesh.order
                .extend([a, a + side, a + 1, a + 1, a + side, a + side + 1]);
        }
    }
    #[allow(clippy::type_complexity)]
    let edges: [fn(u16, u16) -> (u16, u16); 4] = [
        |n, _| (n, 0),
        |n, last| (last, n),
        |n, last| (last - n, last),
        |n, last| (0, last - n),
    ];
    for edge in edges {
        for n in 0..parts {
            let base = (mesh.corners.len() / 3) as u16;
            for (n, down) in [(n, 0.), (n + 1, 0.), (n, 1.), (n + 1, 1.)] {
                let (x, z) = edge(n, parts);
                mesh.corners
                    .extend([x as f32 / parts as f32, z as f32 / parts as f32, down]);
            }
            mesh.order
                .extend([base, base + 1, base + 2, base + 1, base + 3, base + 2]);
        }
    }
    mesh
}

/// A house from afar: -1 to 1 to the sides, and 0 (ground), 1 (eaves) or 2 (ridge) up.
pub fn simple_house() -> Mesh {
    let mut mesh = Mesh {
        corners: Vec::new(),
        order: Vec::new(),
    };
    let mut face = |points: &[[f32; 3]], normal: Vec3| {
        let normal = normal.normalize();
        let base = (mesh.corners.len() / 8) as u16;
        for at in points {
            mesh.corners.extend(at);
            mesh.corners.extend(normal.to_array());
            mesh.corners.extend([0., 0.]);
        }
        for n in 1..points.len() as u16 - 1 {
            mesh.order.extend([base, base + n, base + n + 1]);
        }
    };
    for s in [-1f32, 1.] {
        // The gable ends look along z, as the front does.
        face(
            &[
                [-1., 0., s],
                [-1., 1., s],
                [0., 2., s],
                [1., 1., s],
                [1., 0., s],
            ],
            Vec3::Z * s,
        );
        face(
            &[[s, 0., -1.], [s, 1., -1.], [s, 1., 1.], [s, 0., 1.]],
            Vec3::X * s,
        );
        face(
            &[[s, 1., -1.], [0., 2., -1.], [0., 2., 1.], [s, 1., 1.]],
            Vec3::new(s, 1., 0.),
        );
    }
    mesh
}

/// What a surface is made of, as the shader knows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Stuff {
    Boards,
    Trim,
    Glass,
    Shingles,
    Door,
    Brick,
    Stone,
    /// Boards that nobody painted.
    Bare,
    Tar,
    /// How houses look from afar.
    #[allow(dead_code, reason = "only the shader gives it")]
    Far,
    Metal,
    Plaster,
    Earth,
    Grass,
    Sign,
    /// A shop's window, with goods.
    Shop,
    /// Shingles on a wall, painted.
    Scales,
    Dark,
    Canvas,
    Clock,
    Bills,
    /// Painted on a wall.
    Advert,
}

/// The pieces that buildings are made of. Each is one mesh that is drawn many times.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum Form {
    /// A box. Its top can be smaller than its foot, down to a point.
    Box,
    /// The same, round.
    Round,
    /// A roof's shape with its ridge along z. The ridge can be shorter than the foot.
    Wedge,
    /// The two slopes of a gable roof, with their boards at the ends.
    Slopes,
    Dome,
    /// High at the wall behind, low in front.
    Lean,
    /// Steep on four sides, and flat on top.
    Mansard,
    /// A slanted bay: narrower in front.
    Bay,
    /// A sash window, and one with a hood.
    Window,
    Hooded,
    Arched,
    Pointed,
    /// A tall opening with a round arch.
    Arch,
    Panels,
    Shop,
    Bracket,
    Column,
    /// Two metres of fence.
    Pickets,
    /// A round plate that looks ahead.
    Plate,
    Barrel,
}

pub const FORMS: [Form; 20] = [
    Form::Box,
    Form::Round,
    Form::Wedge,
    Form::Slopes,
    Form::Dome,
    Form::Lean,
    Form::Mansard,
    Form::Bay,
    Form::Window,
    Form::Hooded,
    Form::Arched,
    Form::Pointed,
    Form::Arch,
    Form::Panels,
    Form::Shop,
    Form::Bracket,
    Form::Column,
    Form::Pickets,
    Form::Plate,
    Form::Barrel,
];

/// One corner of a piece: where it is in parts of the piece's half size, plus metres that stay the
/// same however large the piece is.
#[derive(Clone, Copy)]
struct Corner(Vec3, Vec3);

const ZERO: Vec3 = Vec3::ZERO;

/// Takes the piece's own stuff.
const OWN: f32 = -1.;

/// Numbers for each corner of a piece: place, metres, normal, stuff, and the turn on round ones.
pub const CORNER: usize = 11;

struct Maker(Mesh);

impl Maker {
    /// A flat face. A normal that is shorter than 1 stays as it is when the piece is stretched.
    fn face(&mut self, corners: &[Corner], normal: Vec3, stuff: f32) {
        let base = (self.0.corners.len() / CORNER) as u16;
        for Corner(at, more) in corners {
            self.corner(*at, *more, normal, stuff, 0.);
        }
        for n in 1..corners.len() as u16 - 1 {
            self.0.order.extend([base, base + n, base + n + 1]);
        }
    }

    fn corner(&mut self, at: Vec3, more: Vec3, normal: Vec3, stuff: f32, turn: f32) {
        let corners = &mut self.0.corners;
        corners.extend(at.to_array());
        corners.extend(more.to_array());
        corners.extend(normal.to_array());
        corners.extend([stuff, turn]);
    }

    /// A block between two corners, with its back if somebody sees it.
    fn block(&mut self, a: Corner, b: Corner, stuff: f32, back: bool) {
        let pick = |x: bool, y: bool, z: bool| {
            let p = |n: fn(&Corner) -> Vec3| {
                let (a, b) = (n(&a), n(&b));
                Vec3::new(
                    if x { b.x } else { a.x },
                    if y { b.y } else { a.y },
                    if z { b.z } else { a.z },
                )
            };
            Corner(p(|c| c.0), p(|c| c.1))
        };
        let (o, i) = (false, true);
        let c = pick;
        self.face(
            &[c(o, o, o), c(o, i, o), c(i, i, o), c(i, o, o)],
            -Vec3::Z,
            stuff,
        );
        if back {
            self.face(
                &[c(i, o, i), c(i, i, i), c(o, i, i), c(o, o, i)],
                Vec3::Z,
                stuff,
            );
        }
        self.face(
            &[c(o, o, i), c(o, i, i), c(o, i, o), c(o, o, o)],
            -Vec3::X,
            stuff,
        );
        self.face(
            &[c(i, o, o), c(i, i, o), c(i, i, i), c(i, o, i)],
            Vec3::X,
            stuff,
        );
        self.face(
            &[c(o, i, o), c(o, i, i), c(i, i, i), c(i, i, o)],
            Vec3::Y,
            stuff,
        );
        self.face(
            &[c(o, o, o), c(i, o, o), c(i, o, i), c(o, o, i)],
            -Vec3::Y,
            stuff,
        );
    }

    /// A block on a wall: from `a` to `b` in parts of the piece and metres, `out` metres thick.
    fn on(&mut self, a: [f32; 4], b: [f32; 4], out: f32, stuff: f32) {
        let corner =
            |p: [f32; 4], z: f32| Corner(Vec3::new(p[0], p[1], 0.), Vec3::new(p[2], p[3], -z));
        self.block(corner(a, out), corner(b, 0.), stuff, false);
    }

    /// Something turned on a lathe: each ring is a radius, a height and metres to both.
    fn lathe(&mut self, rings: &[([f32; 2], [f32; 2])], parts: u16, stuff: f32, soft: bool) {
        for pair in rings.windows(2) {
            let ((low, low_more), (high, high_more)) = (pair[0], pair[1]);
            let base = (self.0.corners.len() / CORNER) as u16;
            for n in 0..=parts {
                let turn = n as f32 / parts as f32 * std::f32::consts::TAU;
                let way = Vec3::new(turn.sin(), 0., -turn.cos());
                for (ring, more) in [(low, low_more), (high, high_more)] {
                    let at = way * ring[0] + Vec3::Y * ring[1];
                    let normal = if soft && at != ZERO {
                        at.normalize()
                    } else {
                        let rise = Vec3::new(high[0] + high_more[0], high[1] + high_more[1], 0.)
                            - Vec3::new(low[0] + low_more[0], low[1] + low_more[1], 0.);
                        (way * rise.y - Vec3::Y * rise.x).normalize_or_zero()
                    };
                    let more = way * more[0] + Vec3::Y * more[1];
                    self.corner(at, more, normal, stuff, turn + 1.);
                }
            }
            for n in 0..parts * 2 {
                if n % 2 == 0 {
                    let a = base + n;
                    self.0.order.extend([a, a + 1, a + 2, a + 2, a + 1, a + 3]);
                }
            }
        }
    }

    /// An arch of straight pieces: points from its left foot over the top to the right one.
    fn arch(pointed: bool) -> Vec<[f32; 2]> {
        (0..=10)
            .map(|n| {
                let turn = n as f32 / 10. * std::f32::consts::PI;
                let (x, mut y) = (-turn.cos(), turn.sin());
                if pointed {
                    y = (1. - x.abs()).powf(0.62) * 1.25;
                }
                [x, y]
            })
            .collect()
    }

    /// An opening with an arch. Its width decides how high the arch is, which the shader knows as
    /// a height of -3 and less: -3 is where the arch begins, and -4 a half width above.
    fn arched(&mut self, pointed: bool, inside: f32, frame: f32, bar: bool) {
        let line = Self::arch(pointed);
        let at = |p: &[f32; 2], more: f32, out: f32| {
            let grow = Vec3::new(p[0], p[1], 0.).normalize_or_zero() * more;
            Corner(Vec3::new(p[0], -3. - p[1], 0.), grow - Vec3::Z * out)
        };
        let foot = |x: f32, more: f32, out: f32| {
            Corner(Vec3::new(x, -1., 0.), Vec3::new(x * more, 0., -out))
        };
        let mut inner = vec![foot(1., 0., 0.03), foot(-1., 0., 0.03)];
        inner.extend(line.iter().map(|p| at(p, 0., 0.03)));
        inner.push(foot(1., 0., 0.03));
        inner.reverse();
        // As a fan around the middle of its foot, as it is not a simple shape.
        for pair in inner.windows(2) {
            let middle = Corner(Vec3::new(0., -1., 0.), Vec3::Z * -0.03);
            self.face(&[middle, pair[1], pair[0]], -Vec3::Z, inside);
        }
        let mut edge: Vec<(Corner, Corner, Corner)> = Vec::new();
        let mut add = |make: &dyn Fn(f32, f32) -> Corner| {
            edge.push((make(0., 0.14), make(frame, 0.14), make(frame, 0.)));
        };
        add(&|more, out| foot(-1., more, out));
        for p in &line {
            add(&|more, out| at(p, more, out));
        }
        add(&|more, out| foot(1., more, out));
        for pair in edge.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            self.face(&[a.0, a.1, b.1, b.0], -Vec3::Z, Stuff::Trim as u8 as f32);
            let side = (b.1.0 - a.1.0).cross(Vec3::Z);
            let side = if side == ZERO {
                Vec3::Y
            } else {
                Vec3::new(a.1.1.x + b.1.1.x, a.1.1.y + b.1.1.y, 0.)
            };
            self.face(&[a.1, a.2, b.2, b.1], side, Stuff::Trim as u8 as f32);
        }
        if bar {
            let trim = Stuff::Trim as u8 as f32;
            self.on([0., -1., -0.03, 0.], [0., -3., 0.03, 0.], 0.09, trim);
            self.on([-1., 0., 0., -0.03], [1., 0., 0., 0.03], 0.08, trim);
            self.on([-1., -1., -0.16, -0.12], [1., -1., 0.16, 0.], 0.2, trim);
        }
    }
}

/// The mesh of a piece, which reaches from -1 to 1 in each direction and looks to -z. What lies on
/// a wall begins at 0 and comes out of it.
pub fn piece(form: Form, fine: bool) -> Mesh {
    let mut m = Maker(Mesh {
        corners: Vec::new(),
        order: Vec::new(),
    });
    let v = Vec3::new;
    let c = |x: f32, y: f32, z: f32| Corner(v(x, y, z), ZERO);
    let (trim, glass) = (Stuff::Trim as u8 as f32, Stuff::Glass as u8 as f32);
    match form {
        Form::Box => m.block(c(-1., -1., -1.), c(1., 1., 1.), OWN, true),
        Form::Round => {
            m.lathe(&[([1., -1.], [0.; 2]), ([1., 1.], [0.; 2])], 16, OWN, false);
            m.lathe(&[([1., 1.], [0.; 2]), ([0., 1.], [0.; 2])], 16, OWN, false);
        }
        Form::Wedge => {
            for s in [-1f32, 1.] {
                m.face(
                    &[c(-1., -1., s), c(0., 1., s), c(1., -1., s)],
                    v(0., 0., s),
                    OWN,
                );
                m.face(
                    &[c(s, -1., -1.), c(0., 1., -1.), c(0., 1., 1.), c(s, -1., 1.)],
                    v(2. * s, 1., 0.),
                    OWN,
                );
            }
        }
        Form::Slopes => {
            for s in [-1f32, 1.] {
                let p = |x: f32, y: f32, z: f32, up: f32| Corner(v(x, y, z), v(0., up, 0.));
                let quad = |up: f32| {
                    [
                        p(s, -1., -1., up),
                        p(0., 1., -1., up),
                        p(0., 1., 1., up),
                        p(s, -1., 1., up),
                    ]
                };
                m.face(&quad(0.06), v(2. * s, 1., 0.), OWN);
                m.face(&quad(-0.05), v(-2. * s, -1., 0.), trim);
                for z in [-1f32, 1.] {
                    m.face(
                        &[
                            p(s, -1., z, -0.2),
                            p(s, -1., z, 0.07),
                            p(0., 1., z, 0.07),
                            p(0., 1., z, -0.24),
                        ],
                        v(0., 0., z),
                        trim,
                    );
                }
                m.face(
                    &[
                        p(s, -1., -1., -0.1),
                        p(s, -1., 1., -0.1),
                        p(s, -1., 1., 0.07),
                        p(s, -1., -1., 0.07),
                    ],
                    v(s, 0., 0.),
                    trim,
                );
            }
        }
        Form::Dome => {
            let rings: Vec<_> = (0..=8)
                .map(|n| {
                    let turn = n as f32 / 8. * std::f32::consts::FRAC_PI_2;
                    ([turn.cos(), turn.sin()], [0.; 2])
                })
                .collect();
            m.lathe(&rings, 24, OWN, true);
        }
        Form::Lean => {
            m.face(
                &[
                    c(-1., -1., -1.),
                    c(-1., 1., 1.),
                    c(1., 1., 1.),
                    c(1., -1., -1.),
                ],
                v(0., 1., -1.),
                OWN,
            );
            m.face(
                &[c(-1., -1., 1.), c(-1., 1., 1.), c(-1., -1., -1.)],
                -Vec3::X,
                trim,
            );
            m.face(
                &[c(1., -1., -1.), c(1., 1., 1.), c(1., -1., 1.)],
                Vec3::X,
                trim,
            );
            m.block(
                Corner(v(-1., -1., -1.), v(-0.05, -0.16, -0.05)),
                Corner(v(1., -1., 1.), v(0.05, 0., 0.)),
                trim,
                true,
            );
        }
        Form::Mansard => {
            let in_ = 0.85;
            let top = |x: f32, z: f32| Corner(v(x, 1., z), v(-x * in_, 0., -z * in_));
            for s in [-1f32, 1.] {
                m.face(
                    &[c(-1., -1., s), top(-1., s), top(1., s), c(1., -1., s)],
                    v(0., 0.25, s * 0.8),
                    OWN,
                );
                m.face(
                    &[c(s, -1., -1.), top(s, -1.), top(s, 1.), c(s, -1., 1.)],
                    v(s * 0.8, 0.25, 0.),
                    OWN,
                );
            }
            m.face(
                &[top(-1., -1.), top(-1., 1.), top(1., 1.), top(1., -1.)],
                Vec3::Y,
                Stuff::Tar as u8 as f32,
            );
        }
        Form::Bay => {
            // The front is narrower by what the bay comes out, at 45 degrees and a bit.
            let front = |x: f32, y: f32| Corner(v(x, y, -1.), v(-x * 0.72, 0., 0.));
            m.face(
                &[
                    front(-1., -1.),
                    front(-1., 1.),
                    front(1., 1.),
                    front(1., -1.),
                ],
                -Vec3::Z,
                OWN,
            );
            for s in [-1f32, 1.] {
                m.face(
                    &[c(s, -1., 0.), c(s, 1., 0.), front(s, 1.), front(s, -1.)],
                    v(s * 0.62, 0., -0.5),
                    OWN,
                );
            }
            m.face(
                &[front(-1., 1.), c(-1., 1., 0.), c(1., 1., 0.), front(1., 1.)],
                Vec3::Y,
                OWN,
            );
            m.face(
                &[
                    front(-1., -1.),
                    front(1., -1.),
                    c(1., -1., 0.),
                    c(-1., -1., 0.),
                ],
                -Vec3::Y,
                OWN,
            );
        }
        Form::Window | Form::Hooded if !fine => {
            m.on([-1., -1., -0.1, 0.], [1., 1., 0.1, 0.12], 0.06, trim);
            m.on([-1., -1., 0., 0.], [1., 1., 0., 0.], 0.08, glass);
        }
        Form::Window | Form::Hooded => {
            m.on([-1., -1., 0., 0.], [1., 0., 0., 0.], 0.02, glass);
            m.on([-1., 0., 0., 0.], [1., 1., 0., 0.], 0.045, glass);
            m.on([-1., -1., -0.1, 0.], [-1., 1., 0., 0.], 0.11, trim);
            m.on([1., -1., 0., 0.], [1., 1., 0.1, 0.], 0.11, trim);
            m.on([-1., 0., 0., -0.03], [1., 0., 0., 0.03], 0.07, trim);
            m.on([-1., -1., -0.16, -0.1], [1., -1., 0.16, 0.], 0.19, trim);
            m.on([-1., 1., -0.1, 0.], [1., 1., 0.1, 0.12], 0.12, trim);
            if form == Form::Hooded {
                m.on([-1., 1., -0.2, 0.3], [1., 1., 0.2, 0.4], 0.28, trim);
                m.on([-1., 1., -0.12, 0.12], [1., 1., 0.12, 0.3], 0.1, trim);
                for s in [-1f32, 1.] {
                    let (a, b) = (s * 0.1 - 0.06, s * 0.1 + 0.06);
                    m.on([s, 1., a, 0.0], [s, 1., b, 0.3], 0.2, trim);
                    m.on([s, -1., a, -0.24], [s, -1., b, -0.1], 0.12, trim);
                }
            }
        }
        Form::Arched => m.arched(false, glass, 0.12, fine),
        Form::Pointed => m.arched(true, glass, 0.12, fine),
        Form::Arch => m.arched(false, OWN, 0.28, false),
        Form::Panels => {
            m.on([-1., -1., 0., 0.], [1., 1., 0., 0.], 0.04, OWN);
            for s in [-1f32, 1.] {
                let (a, b) = if s < 0. { (-1., 0.) } else { (0., 1.) };
                for (low, high) in [(-1., -0.25), (-0.2, 1.)] {
                    m.on([a, low, 0.09, 0.1], [b, high, -0.09, -0.1], 0.065, OWN);
                }
                m.on(
                    [s, -1., s * 0.08 - 0.08, 0.],
                    [s, 1., s * 0.08 + 0.08, 0.1],
                    0.14,
                    trim,
                );
            }
            m.on([-1., 1., -0.16, 0.], [1., 1., 0.16, 0.14], 0.14, trim);
        }
        Form::Shop => {
            // From the walk: a panel, the large pane, a bar, and small panes above.
            m.on(
                [-1., -1., 0., 0.],
                [1., -1., 0., 0.55],
                0.12,
                Stuff::Door as u8 as f32,
            );
            m.on(
                [-1., -1., 0., 0.55],
                [1., 1., 0., -0.7],
                0.04,
                Stuff::Shop as u8 as f32,
            );
            m.on([-1., 1., 0., -0.7], [1., 1., 0., -0.58], 0.1, trim);
            m.on([-1., 1., 0., -0.58], [1., 1., 0., 0.], 0.05, glass);
            for s in [-1f32, 1.] {
                m.on(
                    [s, -1., s * 0.02 - 0.09, 0.],
                    [s, 1., s * 0.02 + 0.09, 0.],
                    0.18,
                    trim,
                );
            }
        }
        Form::Bracket => {
            m.block(c(-1., 0., -1.), c(1., 1., 0.), OWN, false);
            m.block(c(-0.8, -1., -0.45), c(0.8, 0., 0.), OWN, false);
        }
        Form::Column => {
            m.lathe(
                &[([1., -1.], [0.; 2]), ([0.84, 1.], [0.; 2])],
                if fine { 12 } else { 6 },
                OWN,
                false,
            );
            if fine {
                m.block(
                    Corner(v(-1.25, -1., -1.25), ZERO),
                    Corner(v(1.25, -1., 1.25), v(0., 0.14, 0.)),
                    OWN,
                    true,
                );
                m.block(
                    Corner(v(-1.3, 1., -1.3), v(0., -0.14, 0.)),
                    c(1.3, 1., 1.3),
                    OWN,
                    true,
                );
            }
        }
        Form::Pickets => {
            for (low, high) in [(-0.6, -0.45), (0.45, 0.6)] {
                m.block(c(-1., low, 0.2), c(1., high, 1.), OWN, true);
            }
            let count = if fine { 12 } else { 6 };
            for n in 0..count {
                let x = (n as f32 + 0.5) / count as f32 * 2. - 1.;
                let wide = 0.55 / count as f32;
                m.block(c(x - wide, -1., -1.), c(x + wide, 1., 0.2), OWN, true);
            }
        }
        Form::Plate => {
            let parts = 24;
            let at = |n: u16, z: f32| {
                let turn = n as f32 / parts as f32 * std::f32::consts::TAU;
                c(turn.sin(), turn.cos(), z)
            };
            for n in 0..parts {
                m.face(&[c(0., 0., -1.), at(n + 1, -1.), at(n, -1.)], -Vec3::Z, OWN);
                let side = at(n, 0.).0 + at(n + 1, 0.).0;
                m.face(
                    &[at(n, -1.), at(n + 1, -1.), at(n + 1, 0.), at(n, 0.)],
                    side,
                    OWN,
                );
            }
        }
        Form::Barrel => {
            let parts = 12;
            // An old cannon: thick behind, thin in front.
            let rings = [
                (1., 0.02),
                (0.9, 1.),
                (0.2, 0.95),
                (-0.9, 0.55),
                (-1., 0.66),
                (-1., 0.3),
            ];
            for pair in rings.windows(2) {
                let at = |(z, wide): (f32, f32), n: u16| {
                    let turn = n as f32 / parts as f32 * std::f32::consts::TAU;
                    c(turn.sin() * wide, turn.cos() * wide, z)
                };
                for n in 0..parts {
                    let corners = [
                        at(pair[0], n),
                        at(pair[0], n + 1),
                        at(pair[1], n + 1),
                        at(pair[1], n),
                    ];
                    let out = corners
                        .iter()
                        .map(|one| v(one.0.x, one.0.y, 0.))
                        .sum::<Vec3>();
                    m.face(
                        &corners,
                        (out.normalize_or_zero() + v(0., 0., (pair[0].1 - pair[1].1) * -0.3)) * 0.8,
                        OWN,
                    );
                }
            }
        }
    }
    m.0
}
