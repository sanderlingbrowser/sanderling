// The light of a scene, one path for each pixel and call. See README.md.

struct View {
    eye: vec3f, lens: f32,
    right: vec3f, focus: f32,
    up: vec3f, half_wide: f32,
    ahead: vec3f, half_high: f32,
    sun: vec3f, sun_spread: f32,
    sun_color: vec3f, sun_sky: f32,
    high: vec3f, clouds: f32,
    low: vec3f, glow: f32,
    ground: vec3f, lights: u32,
    cloud: vec3f, cloud_seed: f32,
    mist: vec3f, mist_dense: f32,
    mist_fall: f32, mist_ahead: f32, top: u32, bounces: u32,
    size: vec2u, corner: vec2u,
    sample: u32, calm: f32, mist_base: f32, stars: f32,
}
struct Node { a_low: vec3f, a: u32, a_high: vec3f, a_count: u32, b_low: vec3f, b: u32, b_high: vec3f, b_count: u32 }
struct Corner { x: f32, y: f32, z: f32, way: u32, color: u32 }
struct Placed { x: vec4f, y: vec4f, z: vec4f, tint: vec3f, root: u32, soft: vec3f, surface: u32 }
struct Surface {
    color: vec3f, rough: f32,
    deep: vec3f, kind: u32,
    metal: f32, coat: f32, coat_rough: f32, through: f32,
    shine: f32, bump: f32, bump_size: f32, soft: f32,
    glow: vec3f, mottle: f32,
}
struct Light { at: vec3f, wide: f32, color: vec3f, pad: f32 }
struct Pixel { color: vec4f, half: vec4f, albedo: vec4f, normal: vec4f }

@group(0) @binding(0) var<uniform> view: View;
@group(0) @binding(1) var<storage, read> nodes: array<Node>;
@group(0) @binding(2) var<storage, read> triangles: array<vec4u>; // Three corners and the surface.
@group(0) @binding(3) var<storage, read> corners: array<Corner>;
@group(0) @binding(4) var<storage, read> placed: array<Placed>;
@group(0) @binding(5) var<storage, read> surfaces: array<Surface>;
@group(0) @binding(6) var<storage, read> lights: array<Light>;
@group(0) @binding(7) var<storage, read_write> pixels: array<Pixel>;

const PI = 3.14159265;
const FAR = 1e9;
const SOLID = 0u;   // Lets no light in, or a little through a thin leaf or feather.
const WAX = 1u;     // Light wanders about inside.
const CLEAR = 2u;   // Glass and water with an inside.
const PANE = 3u;    // A thin clear skin, such as the front of an eye or a bubble.

var<private> seed: u32;
fn luck() -> f32 {
    seed = seed * 747796405u + 2891336453u;
    let w = ((seed >> ((seed >> 28u) + 4u)) ^ seed) * 277803737u;
    return f32(((w >> 22u) ^ w) >> 8u) / 16777216.0;
}
fn mix_bits(v: u32) -> u32 {
    var x = v;
    x = (x ^ (x >> 16u)) * 0x7feb352du;
    x = (x ^ (x >> 15u)) * 0x846ca68bu;
    return x ^ (x >> 16u);
}

fn corner(i: u32) -> vec3f { let c = &corners[i]; return vec3f((*c).x, (*c).y, (*c).z); }
fn unpack_way(p: u32) -> vec3f {
    let e = unpack2x16snorm(p);
    var v = vec3f(e.x, e.y, 1.0 - abs(e.x) - abs(e.y));
    let t = max(-v.z, 0.0);
    v.x += select(t, -t, v.x >= 0.0);
    v.y += select(t, -t, v.y >= 0.0);
    return normalize(v);
}
fn unpack_color(p: u32) -> vec3f { let c = unpack4x8unorm(p).xyz; return c * c; }

struct Hit { far: f32, u: f32, v: f32, triangle: u32, instance: u32 }
struct Ray { o: vec3f, d: vec3f, inv: vec3f }

fn box_far(low: vec3f, high: vec3f, r: Ray, most: f32) -> f32 {
    let a = (low - r.o) * r.inv;
    let b = (high - r.o) * r.inv;
    let n = min(a, b);
    let f = max(a, b);
    let near = max(max(n.x, n.y), max(n.z, 0.0));
    let out = min(min(f.x, f.y), min(f.z, most));
    return select(FAR, near, near <= out * 1.0000004);
}
fn ray(o: vec3f, d: vec3f) -> Ray {
    let s = select(d, vec3f(1e-12), abs(d) < vec3f(1e-12));
    return Ray(o, d, 1.0 / s);
}

var<private> stack: array<u32, 64>;
var<private> seen: vec3f; // What is left of light on its way past clear things.

// The nearest hit, or with `shadow` only how much light gets through (in `seen`).
fn trace(o: vec3f, d: vec3f, most: f32, shadow: bool) -> Hit {
    var hit = Hit(most, 0.0, 0.0, 0u, 0u);
    hit.triangle = 0xffffffffu;
    seen = vec3f(1.0);
    let whole = ray(o, d);
    var r = whole;
    var depth = 0u;
    var inside = 0u; // The stack's height at which the current thing ends.
    var instance = 0u;
    var low = false;
    var at = view.top;
    loop {
        if (at & 0x80000000u) != 0u {
            instance = at & 0x7fffffffu;
            let p = &placed[instance];
            let x = (*p).x; let y = (*p).y; let z = (*p).z;
            let q = vec4f(whole.o, 1.0);
            r = ray(vec3f(dot(x, q), dot(y, q), dot(z, q)), vec3f(dot(x.xyz, d), dot(y.xyz, d), dot(z.xyz, d)));
            low = true;
            inside = depth;
            at = (*p).root;
        }
        let n = nodes[at];
        var near_a = box_far(n.a_low, n.a_high, r, hit.far);
        var near_b = box_far(n.b_low, n.b_high, r, hit.far);
        for (var side = 0u; side < 2u; side++) {
            let first = select(n.a, n.b, side == 1u);
            let count = select(n.a_count, n.b_count, side == 1u);
            let near = select(near_a, near_b, side == 1u);
            if count == 0u || near >= FAR { continue; }
            if side == 0u { near_a = FAR; } else { near_b = FAR; }
            for (var i = first; i < first + count; i++) {
                let names = triangles[i];
                let v0 = corner(names.x);
                let e1 = corner(names.y) - v0;
                let e2 = corner(names.z) - v0;
                let h = cross(r.d, e2);
                let det = dot(e1, h);
                if det == 0.0 { continue; }
                let f = 1.0 / det;
                let s = r.o - v0;
                let u = f * dot(s, h);
                if u < 0.0 || u > 1.0 { continue; }
                let q = cross(s, e1);
                let v = f * dot(r.d, q);
                if v < 0.0 || u + v > 1.0 { continue; }
                let t = f * dot(e2, q);
                if t <= 0.0 || t >= hit.far { continue; }
                if shadow {
                    var m = placed[instance].surface;
                    if m == 0xffffffffu { m = names.w; }
                    let kind = surfaces[m].kind;
                    if kind >= CLEAR {
                        seen *= select(vec3f(0.96), surfaces[m].color * 0.95, kind == CLEAR);
                        continue;
                    }
                    seen = vec3f(0.0);
                    hit.triangle = i;
                    return hit;
                }
                hit = Hit(t, u, v, i, instance);
            }
        }
        // `select` above changes what the second side sees, so it is asked again by distance.
        let go_a = near_a < FAR && near_a <= hit.far;
        let go_b = near_b < FAR && near_b <= hit.far;
        if go_a && go_b {
            if near_a <= near_b { stack[depth] = n.b; at = n.a; } else { stack[depth] = n.a; at = n.b; }
            depth++;
            continue;
        }
        if go_a { at = n.a; continue; }
        if go_b { at = n.b; continue; }
        if low && depth == inside { low = false; r = whole; }
        if depth == 0u { break; }
        depth--;
        at = stack[depth];
    }
    return hit;
}

fn chance3(p: vec3f) -> f32 {
    let q = vec3u(bitcast<u32>(i32(p.x)), bitcast<u32>(i32(p.y)), bitcast<u32>(i32(p.z)));
    return f32(mix_bits(q.x * 73856093u ^ q.y * 19349663u ^ q.z * 83492791u) >> 8u) / 16777216.0;
}
fn noise(p: vec3f) -> f32 {
    let i = floor(p);
    let f = p - i;
    let s = f * f * (3.0 - 2.0 * f);
    let o = vec2f(0.0, 1.0);
    return mix(
        mix(mix(chance3(i), chance3(i + o.yxx), s.x), mix(chance3(i + o.xyx), chance3(i + o.yyx), s.x), s.y),
        mix(mix(chance3(i + o.xxy), chance3(i + o.yxy), s.x), mix(chance3(i + o.xyy), chance3(i + o.yyy), s.x), s.y), s.z);
}
fn rough_noise(p: vec3f) -> f32 {
    return noise(p) * 0.5 + noise(p * 2.03 + 7.1) * 0.25 + noise(p * 4.1 + 3.7) * 0.125 + noise(p * 8.2 + 1.9) * 0.0625;
}

// How dense a piled-up cloud is at p, in kilometres. Flat below, heaped above.
const CLOUD_LOW = 0.9;
const CLOUD_HIGH = 2.9;
fn heap(p: vec3f, fine: bool) -> f32 {
    let h = (p.y - CLOUD_LOW) / (CLOUD_HIGH - CLOUD_LOW);
    if h <= 0.0 || h >= 1.0 { return 0.0; }
    let q = p + vec3f(view.cloud_seed * 7.3, 0.0, view.cloud_seed * 3.1);
    let wide = noise(vec3f(q.x * 0.42, 3.0, q.z * 0.42)) * 0.7 + noise(vec3f(q.x * 1.1, 9.0, q.z * 1.1)) * 0.3;
    let edge = 0.80 - view.clouds * 0.50;
    let top = smoothstep(edge, edge + 0.34, wide);
    if top <= 0.0 { return 0.0; }
    var puff = noise(q * 2.3) * 0.56 + noise(q * 5.1 + 3.0) * 0.28;
    if fine { puff += noise(q * 11.0 + 7.0) * 0.14 + noise(q * 23.0 + 1.0) * 0.07; } else { puff += 0.105; }
    let body = top * 1.05 - h * 1.25 + (puff - 0.52) * 1.15 - 0.10;
    return clamp(body * 5.0, 0.0, 1.0) * smoothstep(0.0, 0.05, h);
}

// Clouds as far as the eye sees them, over the sky `c`.
fn clouds(d: vec3f, c: vec3f) -> vec3f {
    if d.y < 0.015 { return c; }
    let near = CLOUD_LOW / d.y;
    let far = min(CLOUD_HIGH / d.y, near + 9.0);
    if near > 45.0 { return c; }
    let steps = 20.0;
    let step = (far - near) / steps;
    let toward = max(dot(d, view.sun), 0.0);
    // Light that goes straight on through thin edges.
    let silver = view.sun_color * view.sun_sky * view.glow * (pow(toward, 5.0) * 0.35 + pow(toward, 40.0) * 1.2);
    let sun = normalize(vec3f(view.sun.x, max(view.sun.y, 0.12), view.sun.z));
    var left = 1.0;
    var sum = vec3f(0.0);
    var t = near + step * luck();
    for (var i = 0; i < 20 && left > 0.02; i++) {
        let p = d * t;
        t += step;
        let dense = heap(p, true);
        if dense <= 0.0 { continue; }
        var above = 0.0;
        var reach = 0.07;
        for (var k = 0; k < 4; k++) { above += heap(p + sun * reach, false) * reach; reach *= 2.0; }
        let h = clamp((p.y - CLOUD_LOW) / (CLOUD_HIGH - CLOUD_LOW), 0.0, 1.0);
        // Light scatters on many times, so deep inside some of it is left.
        let lit = exp(-above * 9.0) * 0.72 + exp(-above * 1.8) * 0.28;
        let light = view.cloud * (0.30 + 0.34 * h + 1.45 * lit) + silver * lit;
        let gone = 1.0 - exp(-dense * step * 11.0);
        sum += left * gone * light;
        left *= 1.0 - gone;
    }
    let seen = exp(-near / 16.0) * smoothstep(0.015, 0.05, d.y);
    return mix(c, c * left + sum, seen);
}

fn sky(d: vec3f, with_sun: bool) -> vec3f {
    let y = max(d.y, 0.0);
    var c = mix(view.low, view.high, 1.0 - exp(-y * 3.6));
    let toward = max(dot(d, view.sun), 0.0);
    // The air glows around the sun, more so near the horizon.
    let air = pow(toward, 6.0) * 0.22 + pow(toward, 48.0) * 0.6 + pow(toward, 400.0) * 2.2;
    c += view.sun_color * air * view.glow * view.sun_sky;
    if view.clouds > 0.0 && with_sun {
        c = clouds(d, c);
    } else if view.clouds > 0.0 && d.y > 0.0 {
        let p = d.xz / (d.y + 0.16) * 1.5;
        let shape = rough_noise(vec3f(p.x * 0.8, p.y * 1.7, view.cloud_seed));
        let more = rough_noise(vec3f(p.x * 0.8 + view.sun.x * 0.12, p.y * 1.7 + view.sun.z * 0.12, view.cloud_seed));
        let edge = 1.0 - view.clouds;
        let thick = smoothstep(edge * 0.94, edge * 0.94 + 0.28, shape) * smoothstep(0.0, 0.1, d.y);
        let lit = clamp(0.6 + (shape - more) * 3.5, 0.0, 1.6);
        let bright = view.cloud * (0.55 + 0.6 * lit) + view.sun_color * view.sun_sky * view.glow * pow(toward, 8.0) * 0.5;
        c = mix(c, bright, thick * 0.88);
    }
    if view.stars > 0.0 && d.y > 0.0 {
        let p = d * 210.0;
        let who = chance3(floor(p));
        let f = length(fract(p) - 0.5);
        c += vec3f(0.9, 0.95, 1.0) * view.stars * step(0.994, who) * smoothstep(0.35, 0.0, f) * who * 2.0;
    }
    if d.y < 0.0 { c = mix(view.low, view.ground, smoothstep(0.0, 0.14, -d.y)); }
    if with_sun && dot(d, view.sun) > cos(view.sun_spread) {
        c += view.sun_color / (2.0 * PI * (1.0 - cos(view.sun_spread)));
    }
    return c;
}

fn across(n: vec3f) -> mat3x3f {
    let s = select(-1.0, 1.0, n.z >= 0.0);
    let a = -1.0 / (s + n.z);
    let b = n.x * n.y * a;
    return mat3x3f(vec3f(1.0 + s * n.x * n.x * a, s * b, -s * n.x), vec3f(b, s + n.y * n.y * a, -n.y), n);
}
fn toward_half(n: vec3f) -> vec3f {
    let a = luck() * 2.0 * PI;
    let u = luck();
    let r = sqrt(u);
    return across(n) * vec3f(r * cos(a), r * sin(a), sqrt(max(0.0, 1.0 - u)));
}
fn anywhere() -> vec3f {
    let z = 1.0 - 2.0 * luck();
    let a = luck() * 2.0 * PI;
    let r = sqrt(max(0.0, 1.0 - z * z));
    return vec3f(r * cos(a), r * sin(a), z);
}
fn toward_sun() -> vec3f {
    let c = mix(cos(view.sun_spread), 1.0, luck());
    let s = sqrt(max(0.0, 1.0 - c * c));
    let a = luck() * 2.0 * PI;
    return across(view.sun) * vec3f(s * cos(a), s * sin(a), c);
}

fn facets(nh: f32, a: f32) -> f32 { let d = nh * nh * (a * a - 1.0) + 1.0; return a * a / (PI * d * d); }
fn hidden(x: f32, a: f32) -> f32 { return 2.0 * x / (x + sqrt(a * a + (1.0 - a * a) * x * x)); }
fn mirror(f0: vec3f, c: f32) -> vec3f { let m = clamp(1.0 - c, 0.0, 1.0); let q = m * m; return f0 + (1.0 - f0) * q * q * m; }
fn mirror1(f0: f32, c: f32) -> f32 { let m = clamp(1.0 - c, 0.0, 1.0); let q = m * m; return f0 + (1.0 - f0) * q * q * m; }
// A facet that `v` can see (Heitz 2018).
fn facet(n: vec3f, v: vec3f, a: f32) -> vec3f {
    let b = across(n);
    let w = vec3f(dot(v, b[0]), dot(v, b[1]), dot(v, b[2]));
    let h = normalize(vec3f(a * w.x, a * w.y, w.z));
    let l = h.x * h.x + h.y * h.y;
    let t1 = select(vec3f(1.0, 0.0, 0.0), vec3f(-h.y, h.x, 0.0) / sqrt(max(l, 1e-12)), l > 1e-9);
    let t2 = cross(h, t1);
    let r = sqrt(luck());
    let p = 2.0 * PI * luck();
    let x = r * cos(p);
    let s = 0.5 * (1.0 + h.z);
    let y = mix(sqrt(max(0.0, 1.0 - x * x)), r * sin(p), s);
    let m = x * t1 + y * t2 + sqrt(max(0.0, 1.0 - x * x - y * y)) * h;
    return b * normalize(vec3f(a * m.x, a * m.y, max(1e-6, m.z)));
}

struct Point { at: vec3f, flat_way: vec3f, n: vec3f, color: vec3f, rough: f32, f0: vec3f, out: bool }

// What a point sends on of light from `l`.
fn answer(p: Point, m: Surface, v: vec3f, l: vec3f) -> vec3f {
    let nl = dot(p.n, l);
    let nv = max(dot(p.n, v), 1e-3);
    if nl <= 0.0 {
        if m.through <= 0.0 { return vec3f(0.0); }
        return p.color * m.deep * (m.through * (1.0 - m.metal) * -nl / PI);
    }
    let h = normalize(l + v);
    let nh = max(dot(p.n, h), 0.0);
    let c = max(dot(l, h), 0.0);
    let a = max(p.rough * p.rough, 0.0012);
    let f = mirror(p.f0, c);
    var out = f * (facets(nh, a) * hidden(nl, a) * hidden(nv, a) / (4.0 * nl * nv));
    out += p.color * (1.0 - f) * ((1.0 - m.metal) * (1.0 - m.through) / PI);
    if m.coat > 0.0 {
        let k = max(m.coat_rough * m.coat_rough, 0.0012);
        let cf = mirror1(0.04, c) * m.coat;
        out = out * (1.0 - cf) + cf * (facets(nh, k) * hidden(nl, k) * hidden(nv, k) / (4.0 * nl * nv));
    }
    return out * nl;
}

fn lift(at: vec3f, n: vec3f, d: vec3f) -> vec3f {
    let big = max(max(abs(at.x), abs(at.y)), abs(at.z));
    return at + n * (select(-1.0, 1.0, dot(n, d) > 0.0) * (big * 4e-7 + 1.5e-6));
}

fn mist_thick(y: f32, dy: f32, far: f32) -> f32 {
    let start = view.mist_dense * exp(-max(y - view.mist_base, 0.0) * view.mist_fall);
    let k = dy * view.mist_fall;
    if abs(k) < 1e-5 { return start * far; }
    return start * (1.0 - exp(-clamp(k * far, -40.0, 40.0))) / k;
}
fn ahead_more(c: f32, g: f32) -> f32 {
    let d = 1.0 + g * g - 2.0 * g * c;
    return (1.0 - g * g) / (4.0 * PI * d * sqrt(d));
}

// Light that comes straight from the sun or a lamp.
fn straight(p: Point, m: Surface, v: vec3f) -> vec3f {
    var out = vec3f(0.0);
    if max(view.sun_color.x, view.sun_color.y) > 0.0 {
        let l = toward_sun();
        let a = answer(p, m, v, l);
        if max(a.x, max(a.y, a.z)) > 0.0 {
            trace(lift(p.at, p.flat_way, l), l, FAR, true);
            if seen.x > 0.0 { seen *= exp(-mist_thick(p.at.y, l.y, 1e5)); }
            out += a * seen * view.sun_color;
        }
    }
    if view.lights > 0u {
        let i = min(u32(luck() * f32(view.lights)), view.lights - 1u);
        let q = lights[i];
        let to = q.at - p.at;
        let far2 = dot(to, to);
        let c_most = sqrt(max(0.0, 1.0 - min(q.wide * q.wide / far2, 0.9999)));
        let c = mix(c_most, 1.0, luck());
        let s = sqrt(max(0.0, 1.0 - c * c));
        let w = luck() * 2.0 * PI;
        let l = across(normalize(to)) * vec3f(s * cos(w), s * sin(w), c);
        // A mirror finds lamps by itself.
        var dull = m;
        if m.coat_rough < 0.04 { dull.coat = 0.0; }
        let a = answer(p, dull, v, l);
        if max(a.x, max(a.y, a.z)) > 0.0 {
            trace(lift(p.at, p.flat_way, l), l, sqrt(far2) - q.wide, true);
            out += a * seen * q.color * (2.0 * PI * (1.0 - c_most) * f32(view.lights));
        }
    }
    return out;
}

fn lamp(o: vec3f, d: vec3f, most: f32) -> vec3f {
    var near = most;
    var c = vec3f(-1.0);
    for (var i = 0u; i < view.lights; i++) {
        let q = lights[i];
        let to = q.at - o;
        let b = dot(to, d);
        let k = q.wide * q.wide - dot(to, to) + b * b;
        if k > 0.0 && b - sqrt(k) > 0.0 && b - sqrt(k) < near { near = b - sqrt(k); c = q.color; }
    }
    return c;
}

@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3u) {
    let xy = id.xy + view.corner;
    if any(xy >= view.size) { return; }
    let index = xy.y * view.size.x + xy.x;
    seed = mix_bits(index * 0x9E3779B9u ^ mix_bits(view.sample + 77u));

    // A soft pixel, without hard edges between neighbours.
    let a = luck() * 2.0 * PI;
    let g = sqrt(-2.0 * log(1.0 - luck() * 0.9889)) * 0.43;
    let spot = (vec2f(xy) + 0.5 + vec2f(cos(a), sin(a)) * g) / vec2f(view.size) * 2.0 - 1.0;
    let aim = view.ahead + view.right * (spot.x * view.half_wide) - view.up * (spot.y * view.half_high);
    let w = luck() * 2.0 * PI;
    // A real lens is a little brighter at the rim of its blur.
    let wide = view.lens * pow(luck(), 0.46);
    // Toward the corners the lens cuts its own blur, as cinema lenses do.
    var o = view.eye + (view.right * cos(w) + view.up * sin(w)) * wide;
    var d = normalize(view.eye + aim * view.focus - o);

    var light = vec3f(0.0);
    var left = vec3f(1.0);
    var plain = true;       // The last turn was a mirror or the lens: light sources can be seen.
    var guide_open = true;  // The denoiser's guides are not written yet.
    var albedo = vec3f(1.0);
    var normal = vec3f(0.0);
    var depth = 1e4;
    var inside = 0xffffffffu; // The wax that the path wanders in.
    var steps = 0u;
    var water = vec3f(0.0); // What clear matter takes away per metre.
    var bounce = 0u;
    var travelled = 0.0;
    for (var turn = 0u; turn < 96u; turn++) {
        var most = FAR;
        if inside != 0xffffffffu {
            let m = surfaces[inside];
            // One free way for each colour, weighed together.
            let path = max(m.deep, vec3f(1e-6));
            let total = 1.0 / path;
            let pick = luck();
            let weight = left / max(left.x + left.y + left.z, 1e-9);
            var t = total.x;
            if pick > weight.x { t = total.y; }
            if pick > weight.x + weight.y { t = total.z; }
            let far = -log(1.0 - luck()) / t;
            let hit = trace(o, d, far, false);
            steps++;
            if hit.triangle == 0xffffffffu {
                let e = exp(-total * far);
                let pdf = dot(weight, total * e);
                left *= total * e / max(pdf, 1e-12);
                // The colour that a thick piece should show, turned into what each scatter keeps.
                let c = clamp(m.color * albedo_inside, vec3f(0.0), vec3f(0.985));
                left *= 1.0 - exp(c * (-5.09406 + c * (2.61188 - c * 4.31805)));
                o += d * far;
                d = anywhere();
                if steps > 40u || max(left.x, max(left.y, left.z)) < 0.002 { break; }
                continue;
            }
            let e = exp(-total * hit.far);
            left *= e / max(dot(weight, e), 1e-12);
            let p = surface_at(hit, o, d);
            var q = p;
            let n = select(-p.flat_way, p.flat_way, dot(p.flat_way, d) > 0.0);
            q.flat_way = n;
            q.n = n;
            q.color = vec3f(1.0);
            q.f0 = vec3f(0.0);
            q.rough = 1.0;
            var thin = m;
            thin.coat = 0.0; thin.metal = 0.0; thin.through = 0.0;
            light += calm(left * straight(q, thin, n), bounce);
            inside = 0xffffffffu;
            d = toward_half(n);
            o = lift(p.at, n, d);
            plain = false;
            bounce++;
            continue;
        }
        let hit = trace(o, d, most, false);
        // Mist: what it takes from the light behind it, and the light it sends here itself. Both are
        // worked out for every path, as choosing one of them by chance would speckle far hills.
        if view.mist_dense > 0.0 {
            let way = min(hit.far, 3e4);
            let all = mist_thick(o.y, d.y, way);
            if all > 1e-4 {
                let gone = 1.0 - exp(-all);
                let want = -log(1.0 - luck() * gone);
                let start = view.mist_dense * exp(-max(o.y - view.mist_base, 0.0) * view.mist_fall);
                let k = d.y * view.mist_fall;
                var t = want / start;
                if abs(k) > 1e-5 { t = -log(max(1.0 - want * k / start, 1e-9)) / k; }
                let at = o + d * clamp(t, 0.0, way);
                let l = toward_sun();
                trace(at, l, FAR, true);
                if seen.x > 0.0 { seen *= exp(-mist_thick(at.y, l.y, 1e5)); }
                let straight = view.sun_color * seen * (ahead_more(dot(d, l), view.mist_ahead) * 0.75 + 0.25 / (4.0 * PI));
                let around = mix(view.low, view.high, 0.3) * 0.95 + view.ground * 0.05;
                light += calm(left * view.mist * gone * (straight + around), bounce + 1u);
                left *= 1.0 - gone;
            }
        }
        if view.lights > 0u && plain {
            let c = lamp(o, d, hit.far);
            if c.x >= 0.0 { if bounce > 0u { light += calm(left * c, bounce); break; } }
        }
        if hit.triangle == 0xffffffffu {
            light += calm(left * sky(d, plain), bounce);
            if guide_open { albedo = vec3f(1.0); normal = vec3f(0.0); }
            break;
        }
        var p = surface_at(hit, o, d);
        let m = surfaces[hit_surface(hit)];
        if max(water.x, water.y) > 0.0 { left *= exp(-water * hit.far); }
        travelled += hit.far;
        if max(m.glow.x, max(m.glow.y, m.glow.z)) > 0.0 { light += calm(left * m.glow * p.color, bounce); }
        let v = -d;
        if guide_open && m.kind != PANE {
            guide_open = false;
            albedo = p.color;
            normal = p.n;
            depth = travelled;
        }
        if m.kind == PANE {
            let f = mirror1(0.04, abs(dot(p.n, v))) * m.shine;
            if luck() < f { d = reflect(d, p.n); } else { left *= m.color; }
            o = lift(p.at, p.flat_way, d);
            if p.rough > 0.03 || true { light += pane_sun(p, v, left * m.shine, bounce); }
            continue;
        }
        if m.kind == CLEAR {
            let n = p.n;
            let ratio = select(1.33, 1.0 / 1.33, p.out);
            let c = max(dot(n, v), 0.0);
            let k = 1.0 - ratio * ratio * (1.0 - c * c);
            var f = 1.0;
            if k > 0.0 { let b = select(sqrt(k), c, p.out); f = mirror1(0.02, b); }
            if p.out { light += pane_sun(p, v, left, bounce); }
            if luck() < f {
                d = reflect(d, n);
                if dot(d, p.flat_way) < 0.0 && p.out { d = reflect(d, p.flat_way); }
            } else {
                d = normalize(d * ratio + n * (ratio * c - sqrt(k)));
                water = select(vec3f(0.0), m.deep, p.out);
            }
            o = lift(p.at, p.flat_way, d);
            plain = true;
            if p.out && p.rough > 0.03 { plain = false; }
            bounce++;
            if bounce > view.bounces { break; }
            continue;
        }
        light += calm(left * straight_or_wax(p, m, v), bounce);
        bounce++;
        if bounce > view.bounces { break; }
        // Which way next: off the coat, off the surface, through it or into it.
        let nv = max(dot(p.n, v), 1e-3);
        let coat = mirror1(0.04, nv) * m.coat;
        // What a wet eye mirrors is what one looks at first, so it gets more looks than its share.
        let often = select(coat, max(coat, 0.35), bounce == 1u && m.coat > 0.0);
        if luck() < often {
            left *= coat / often;
            let k = max(m.coat_rough * m.coat_rough, 0.0012);
            let h = facet(p.n, v, k);
            d = reflect(-v, h);
            if dot(d, p.n) <= 0.0 { break; }
            left *= hidden(dot(d, p.n), k);
            plain = m.coat_rough < 0.04;
            o = lift(p.at, p.flat_way, d);
            continue;
        }
        left *= (1.0 - coat) / (1.0 - often);
        let f = mirror(p.f0, nv);
        let most_f = max(f.x, max(f.y, f.z));
        let shiny = select(clamp(most_f, 0.03, 0.9), 1.0, m.metal > 0.99);
        if luck() < shiny {
            let k = max(p.rough * p.rough, 0.0012);
            let h = facet(p.n, v, k);
            d = reflect(-v, h);
            if dot(d, p.n) <= 0.0 { break; }
            left *= mirror(p.f0, max(dot(d, h), 0.0)) * hidden(dot(d, p.n), k) / shiny;
            plain = p.rough < 0.04;
        } else {
            left *= (1.0 - f) * (1.0 - m.metal) / (1.0 - shiny);
            plain = false;
            if m.kind == WAX {
                albedo_inside = p.color / max(m.color, vec3f(0.01));
                inside = hit_surface(hit);
                steps = 0u;
                d = toward_half(-p.n);
                if dot(d, p.flat_way) > 0.0 { d = reflect(d, p.flat_way); }
            } else if luck() < m.through {
                left *= p.color * m.deep;
                d = toward_half(-p.n);
            } else {
                left *= p.color;
                d = toward_half(p.n);
                if dot(d, p.flat_way) < 0.0 && m.through <= 0.0 { d = reflect(d, p.flat_way); }
            }
        }
        o = lift(p.at, p.flat_way, d);
        // A path that hardly carries light any more mostly ends, and the others count for it.
        let carries = max(left.x, max(left.y, left.z));
        if bounce > 3u || carries < 0.3 {
            let keep = min(carries * select(3.3, 1.0, bounce > 3u), 0.96);
            if luck() > keep { break; }
            left /= keep;
        }
    }
    if !(light.x >= 0.0 && light.y >= 0.0 && light.z >= 0.0 && light.x + light.y + light.z < 1e7) { light = vec3f(0.0); }
    let now = &pixels[index];
    let bright = dot(light, vec3f(0.2126, 0.7152, 0.0722));
    (*now).color += vec4f(light, bright * bright);
    if (view.sample & 1u) == 1u { (*now).half += vec4f(light, 1.0); }
    (*now).albedo += vec4f(albedo, min(depth, 1e4));
    (*now).normal += vec4f(normal, 1.0);
}

var<private> albedo_inside: vec3f;

fn straight_or_wax(p: Point, m: Surface, v: vec3f) -> vec3f {
    var q = p;
    // Wax gives its color back where light comes out again; here only its shine counts.
    if m.kind == WAX { q.color = vec3f(0.0); }
    return straight(q, m, v);
}

// The sun's sparkle on water and wet eyes.
fn pane_sun(p: Point, v: vec3f, left: vec3f, bounce: u32) -> vec3f {
    let l = toward_sun();
    let nl = dot(p.n, l);
    if nl <= 0.0 || view.sun_color.x <= 0.0 { return vec3f(0.0); }
    let h = normalize(l + v);
    let k = max(p.rough * p.rough, 0.003);
    let f = mirror1(0.03, max(dot(l, h), 0.0)) * facets(max(dot(p.n, h), 0.0), k) * hidden(nl, k) * hidden(max(dot(p.n, v), 1e-3), k) / (4.0 * max(dot(p.n, v), 1e-3));
    if f < 1e-4 { return vec3f(0.0); }
    trace(lift(p.at, p.flat_way, l), l, FAR, true);
    if seen.x > 0.0 { seen *= exp(-mist_thick(p.at.y, l.y, 1e5)); }
    return calm(left * seen * view.sun_color * f, bounce);
}

fn calm(c: vec3f, bounce: u32) -> vec3f {
    let most = select(view.calm, view.calm * 12.0, bounce == 0u);
    let b = max(c.x, max(c.y, c.z));
    return c * min(1.0, most / max(b, 1e-9));
}

fn hit_surface(hit: Hit) -> u32 {
    let m = placed[hit.instance].surface;
    if m != 0xffffffffu { return m; }
    return triangles[hit.triangle].w;
}

fn surface_at(hit: Hit, o: vec3f, d: vec3f) -> Point {
    let i = placed[hit.instance];
    let names = triangles[hit.triangle];
    let a = corners[names.x];
    let b = corners[names.y];
    let c = corners[names.z];
    let e1 = vec3f(b.x - a.x, b.y - a.y, b.z - a.z);
    let e2 = vec3f(c.x - a.x, c.y - a.y, c.z - a.z);
    let m = surfaces[hit_surface(hit)];
    let w = 1.0 - hit.u - hit.v;
    let local_flat = cross(e1, e2);
    let local = unpack_way(a.way) * w + unpack_way(b.way) * hit.u + unpack_way(c.way) * hit.v;
    var p: Point;
    p.at = o + d * hit.far;
    p.flat_way = normalize(i.x.xyz * local_flat.x + i.y.xyz * local_flat.y + i.z.xyz * local_flat.z);
    p.n = normalize(i.x.xyz * local.x + i.y.xyz * local.y + i.z.xyz * local.z);
    p.out = dot(p.flat_way, d) < 0.0;
    p.color = (unpack_color(a.color) * w + unpack_color(b.color) * hit.u + unpack_color(c.color) * hit.v) * i.tint * m.color;
    if m.soft > 0.0 && dot(i.soft, i.soft) > 0.0 {
        if dot(p.n, i.soft) < 0.0 { p.n = -p.n; }
        p.n = normalize(mix(p.n, i.soft, m.soft));
    }
    if m.mottle > 0.0 { p.color *= 1.0 + m.mottle * (rough_noise(p.at / m.bump_size * 0.37) * 2.1 - 1.0); }
    if m.bump > 0.0 {
        let s = p.at / m.bump_size;
        let e = 0.08;
        let c = rough_noise(s);
        let slope = vec3f(rough_noise(s + vec3f(e, 0.0, 0.0)) - c, rough_noise(s + vec3f(0.0, e, 0.0)) - c, rough_noise(s + vec3f(0.0, 0.0, e)) - c) / e;
        p.n = normalize(p.n - (slope - p.n * dot(slope, p.n)) * m.bump);
    }
    if !p.out { p.flat_way = -p.flat_way; }
    if dot(p.n, p.flat_way) < 0.0 && m.soft <= 0.0 { p.n = -p.n; }
    // A way that looks at us, also where the mesh is coarse.
    let facing = dot(p.n, d);
    if facing > -0.02 { p.n = normalize(p.n - d * (facing + 0.04)); }
    p.rough = clamp(m.rough, 0.02, 1.0);
    p.f0 = mix(vec3f(0.04 * m.shine), p.color, m.metal);
    return p;
}
