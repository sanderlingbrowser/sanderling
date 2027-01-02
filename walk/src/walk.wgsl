struct Scene {
    view: mat4x4f,    // from metres around the eye, as large numbers are not exact enough
    back: mat4x4f,
    shade: array<mat4x4f, 2>,
    eye: vec4f,       // w: seconds
    sun: vec4f,       // w: how far the land has risen, 0 to 1
    size: vec4f,      // metres across, metres down, points across, points down
    near: vec4f,      // where detailed houses are: x, z, how far, how far houses have risen
    more: vec4f,      // heights stretched by, width of a shadow's point near and far, which shadow
    foot: vec4f,      // where the figure stands, from the eye; w: whether the ground stays as printed
    words: vec4f,     // the first picture of letters that has signs; whether there are real posters
    stuffs: array<vec4f, 10>,  // mean colour of each material, and how many metres its picture shows
}
@group(0) @binding(0) var<uniform> scene: Scene;
@group(0) @binding(1) var heights: texture_2d<f32>;
@group(0) @binding(2) var lights: texture_2d<f32>;
@group(0) @binding(3) var sheet: texture_2d<f32>;
@group(0) @binding(4) var soft: sampler;
@group(0) @binding(5) var town: texture_2d<f32>;
@group(1) @binding(0) var shadows: texture_depth_2d_array;
@group(1) @binding(1) var closer: sampler_comparison;
@group(1) @binding(2) var stuffs: texture_2d_array<f32>;
@group(1) @binding(3) var again: sampler;
@group(1) @binding(4) var letters: texture_2d_array<f32>;
@group(1) @binding(5) var posters: texture_2d<f32>;

const HAZE = vec3f(0.62, 0.70, 0.78);
const SUN = vec3f(4.6, 3.75, 2.7);
const SKY = vec3f(0.56, 0.66, 0.84);

fn hash(p: vec2f) -> f32 {
    let q = fract(p * vec2f(0.1031, 0.1030));
    let r = q + dot(q, q.yx + 33.33);
    return fract((r.x + r.y) * r.x);
}
fn noise(p: vec2f) -> f32 {
    let i = floor(p); let f = fract(p); let u = f * f * (3.0 - 2.0 * f);
    return mix(mix(hash(i), hash(i + vec2f(1.0, 0.0)), u.x),
               mix(hash(i + vec2f(0.0, 1.0)), hash(i + vec2f(1.0, 1.0)), u.x), u.y);
}
fn layers(p: vec2f) -> f32 {
    return noise(p) * 0.5 + noise(p * 2.03 + 7.0) * 0.25 + noise(p * 4.1 + 3.0) * 0.15 + noise(p * 8.3) * 0.10;
}
fn sky(way: vec3f) -> vec3f {
    let up = max(way.y, 0.0);
    let near = max(dot(way, scene.sun.xyz), 0.0);
    let low = mix(HAZE, vec3f(1.05, 0.90, 0.70), pow(near, 3.0) * 0.6);
    var color = mix(low, vec3f(0.13, 0.29, 0.62), 1.0 - exp(-up * 3.2));
    let p = way.xz / (up + 0.13);
    let cloud = smoothstep(0.50, 0.78, layers(p * 1.5 + scene.eye.w * 0.003)) * smoothstep(0.015, 0.22, up);
    let edge = smoothstep(0.50, 0.95, layers(p * 1.5 + scene.eye.w * 0.003 - scene.sun.xz * 0.12));
    color = mix(color, mix(vec3f(1.25, 1.17, 1.05), vec3f(0.62, 0.66, 0.74), edge), cloud * 0.85);
    return color + vec3f(1.0, 0.85, 0.6) * (pow(near, 1400.0) * 14.0 + pow(near, 60.0) * 0.35 + pow(near, 8.0) * 0.12);
}
// A film's answer to light: bright things lose their color slowly instead of turning flat.
fn film(x: vec3f) -> vec3f {
    let v = x * 0.62;
    return clamp((v * (2.51 * v + 0.03)) / (v * (2.43 * v + 0.59) + 0.14), vec3f(0.0), vec3f(1.0));
}
fn encode(color: vec3f) -> vec4f { return vec4f(pow(color, vec3f(1.0 / 2.2)), 1.0); }
fn finish(color: vec3f, at: vec3f) -> vec4f {
    let to = at - scene.eye.xyz;
    let far = length(to);
    let way = to / far;
    let fog = (1.0 - exp(-pow(far / 13000.0, 1.25))) * scene.sun.w;
    let near = max(dot(way, scene.sun.xyz), 0.0);
    let haze = mix(HAZE, vec3f(1.05, 0.90, 0.70), pow(near, 3.0) * 0.6);
    return encode(film(mix(color, haze, fog)));
}

// How much sun gets past houses and the figure.
fn part(at: vec3f, which: i32, wide: f32) -> f32 {
    let p = scene.shade[which] * vec4f(at, 1.0);
    let uv = p.xy * vec2f(0.5, -0.5) + 0.5;
    if (any(uv < vec2f(0.004)) || any(uv > vec2f(0.996)) || p.z > 1.0) { return -1.0; }
    var sum = 0.0;
    let size = wide / 2048.0;
    for (var y = -1; y <= 1; y++) { for (var x = -1; x <= 1; x++) {
        sum += textureSampleCompareLevel(shadows, closer, uv + vec2f(f32(x), f32(y)) * size, which, p.z);
    } }
    return sum / 9.0;
}
fn shaded(at: vec3f, normal: vec3f) -> f32 {
    let slant = 1.0 + 2.0 * (1.0 - max(dot(normal, scene.sun.xyz), 0.0));
    let near = part(at + normal * scene.more.y * slant, 0, 1.1);
    if (near >= 0.0) { return near; }
    let far = part(at + normal * scene.more.z * slant, 1, 1.0);
    return select(far, 1.0, far < 0.0);
}
fn uv_of(place: vec2f) -> vec2f { return place / scene.size.xy; }
fn light_at(place: vec2f) -> vec4f {
    return textureSampleLevel(lights, soft, (uv_of(place) * (scene.size.zw - 1.0) + 0.5) / scene.size.zw, 0.0);
}
fn lit(normal: vec3f, at: vec3f, open: f32, hidden: f32) -> vec3f {
    let sun = max(dot(normal, scene.sun.xyz), 0.0) * open;
    let sky = mix(vec3f(0.30, 0.27, 0.22), SKY, normal.y * 0.5 + 0.5);
    // What bounces back from sunny ground and walls.
    let bounce = vec3f(0.30, 0.24, 0.17) * max(0.3 - normal.y * 0.3 + dot(normal.xz, -scene.sun.xz) * 0.35, 0.0);
    return SUN * sun + (sky * 1.05 + bounce) * hidden;
}

// ---- materials

const STREET = 0; const BOARDS = 1; const PARTY = 2; const BRICK = 3; const ROOF = 4;
const WALK = 5; const STONE = 6; const EARTH = 7; const GRASS = 8; const SHOP = 9;

fn dressed() -> bool { return scene.stuffs[0].w > 0.0; }
fn bright(c: vec3f) -> f32 { return dot(c, vec3f(0.3, 0.55, 0.15)); }

struct Stuffed { color: vec3f, slope: vec2f }
// A material's own colour at a place of a wall in metres, and how its surface leans there. Light
// parts of a picture stand out and dark ones are gaps, which is right for stones, boards and grass.
fn stuffed(layer: i32, place: vec2f, high: f32, right: vec2f, down: vec2f) -> Stuffed {
    let scale = vec2f(scene.stuffs[layer].w, scene.stuffs[layer].w * high);
    let uv = place / scale; let dx = right / scale; let dy = down / scale;
    var out: Stuffed;
    out.color = textureSampleGrad(stuffs, again, uv, layer, dx, dy).rgb;
    let step = max(0.0016, 0.5 * max(length(dx), length(dy)));
    let here = bright(out.color);
    let x = bright(textureSampleGrad(stuffs, again, uv + vec2f(step, 0.0), layer, dx, dy).rgb);
    let y = bright(textureSampleGrad(stuffs, again, uv + vec2f(0.0, step), layer, dx, dy).rgb);
    out.slope = clamp((vec2f(here - x, here - y) / (here + 0.05)) * 0.0016 / step, vec2f(-1.0), vec2f(1.0));
    return out;
}
// On open ground nobody should see that the picture repeats, so a larger one lies over it.
fn strewn(layer: i32, p: vec2f, right: vec2f, down: vec2f) -> Stuffed {
    var a = stuffed(layer, p, 1.0, right, down);
    let turn = mat2x2f(0.33, 0.21, -0.21, 0.33);
    let b = stuffed(layer, turn * p + 1.7, 1.0, turn * right, turn * down);
    let t = smoothstep(0.35, 0.65, layers(p * 0.35));
    a.color = mix(a.color, b.color, t * 0.75);
    a.slope = mix(a.slope, b.slope, t * 0.75);
    return a;
}

// ---- ground

struct Ground { @builtin(position) spot: vec4f, @location(0) at: vec3f }

@vertex fn ground(@location(0) corner: vec3f, @location(1) chunk: vec2f) -> Ground {
    let last = scene.size.zw - 1.0;
    let point = min(chunk + corner.xy * 32.0, last);
    let place = point / last * scene.size.xy;
    let high = textureLoad(heights, vec2i(point), 0).r * scene.more.x * scene.sun.w;
    var out: Ground;
    out.at = vec3f(place.x, high - corner.z * 60.0, place.y);
    out.spot = scene.view * vec4f(out.at - scene.eye.xyz, 1.0);
    return out;
}

// The print of the map, its lines drawn sharp however near one is.
fn printed(uv: vec2f, sharp: f32) -> vec3f {
    let size = vec2f(textureDimensions(sheet));
    // Smoother than the card's own way between points.
    let p = uv * size - 0.5;
    let f = fract(p);
    let round = (floor(p) + f * f * f * (f * (f * 6.0 - 15.0) + 10.0) + 0.5) / size;
    let a = textureSample(sheet, soft, uv).rgb;
    let paper = vec3f(0.93, 0.84, 0.55);
    let b = textureSampleLevel(sheet, soft, round, 0.0).rgb;
    let ink = clamp(length(paper - b) * 1.25, 0.0, 1.0);
    let crisp = mix(paper, b * mix(1.0, 0.75, ink), smoothstep(0.18, 0.50, ink));
    return mix(a, crisp, sharp);
}

// Between its points, more exactly than graphics cards do it: a step of theirs can be a hand wide.
fn town_at(uv: vec2f) -> vec2f {
    let size = vec2i(textureDimensions(town));
    let p = uv * vec2f(size) - 0.5;
    let n = vec2i(floor(p)); let f = fract(p);
    let last = size - 1; let least = vec2i(0);
    let a = textureLoad(town, clamp(n, least, last), 0).rg;
    let b = textureLoad(town, clamp(n + vec2i(1, 0), least, last), 0).rg;
    let c = textureLoad(town, clamp(n + vec2i(0, 1), least, last), 0).rg;
    let d = textureLoad(town, clamp(n + vec2i(1, 1), least, last), 0).rg;
    return mix(mix(a, b, f.x), mix(c, d, f.x), f.y);
}

@fragment fn paint_ground(in: Ground) -> @location(0) vec4f {
    let p = in.at.xz;
    let uv = uv_of(p);
    let light = light_at(p);
    let far = distance(in.at, scene.eye.xyz);
    let grain = fwidth(p.x) + fwidth(p.y);
    let print = printed(uv, smoothstep(5.0, 1.5, grain));
    let rise = scene.sun.w;
    let slope = (light.xy * 2.0 - 1.0) * rise;
    var normal = normalize(vec3f(slope.x, sqrt(max(1.0 - dot(slope, slope), 0.05)), slope.y));

    let here = town_at(uv);
    let wall = (here.r * 255.0 - 128.0) / 4.0;
    // Up to the walls of a street there is a walk.
    let street = mix(smoothstep(0.35, 0.65, here.g), smoothstep(0.05, 0.25, here.g), smoothstep(5.0, 3.5, wall));
    let fine = exp(-grain * 14.0);
    let broad = layers(p * 0.07);
    let small = layers(p * 1.3);

    // Dry grass on open land, trodden earth in yards.
    var grass = mix(vec3f(0.115, 0.125, 0.045), vec3f(0.25, 0.205, 0.10), smoothstep(0.3, 0.7, broad));
    grass *= 0.72 + 0.56 * small;
    let blades = noise(p * vec2f(41.0, 37.0)) * 0.6 + noise(p * vec2f(90.0, 97.0)) * 0.4;
    grass *= mix(1.0, 0.62 + 0.76 * blades, fine);
    let yard = mix(vec3f(0.155, 0.120, 0.080), vec3f(0.078, 0.088, 0.042), smoothstep(0.35, 0.6, layers(p * 0.16))) * (0.7 + 0.6 * small) * mix(1.0, 0.7 + 0.6 * blades, fine);
    var real = mix(grass, yard, smoothstep(30.0, 8.0, wall));

    // Streets: basalt blocks, worn and dusty, and walks of planks along the houses.
    let row = floor(p.y / 0.16);
    let block = vec2f(p.x / 0.30 + 0.5 * (row % 2.0) + hash(vec2f(row, 3.0)) * 0.2, p.y / 0.16);
    let edge = abs(fract(block) - 0.5) * vec2f(0.30, 0.16);
    let gap = smoothstep(0.085, 0.060, max(edge.x - 0.07, edge.y));
    var stone = vec3f(0.122, 0.110, 0.100) * (0.75 + 0.55 * hash(floor(block)));
    stone = mix(stone * mix(0.85, mix(0.42, 1.12, gap), fine), vec3f(0.26, 0.20, 0.13), smoothstep(0.42, 0.72, layers(p * 0.21)) * 0.55);
    let walk_edge = smoothstep(3.25, 3.15, wall);
    let plank = fract(p.x * 3.1 + p.y * 3.1);
    var walk = vec3f(0.33, 0.29, 0.235) * (0.82 + 0.30 * small);
    let slab = abs(fract(p / 1.5) - 0.5);
    walk *= 1.0 - 0.35 * fine * smoothstep(0.488, 0.497, max(slab.x, slab.y));
    let curb = smoothstep(0.17, 0.10, abs(wall - 3.2));
    var road = mix(stone, walk, walk_edge);
    road = mix(road, vec3f(0.36, 0.34, 0.31), curb * fine);
    road *= 1.0 - 0.45 * smoothstep(0.55, 0.05, abs(wall - 3.6)) * step(3.3, wall);
    real = mix(real, road, street * smoothstep(-2.0, 0.0, wall));

    var lean = vec2f(0.0);
    if (dressed()) {
        let right = dpdx(p); let down = dpdy(p);
        // All are looked up, as a card wants the same work at every point.
        let earth = strewn(EARTH, p, right, down);
        let grassy = strewn(GRASS, p, right, down);
        let blocks = stuffed(STREET, p, 1.067, right, down);
        let planks = stuffed(WALK, p, 0.933, right, down);
        let broad = 0.75 + 0.5 * layers(p * 0.05);
        let bare = smoothstep(30.0, 8.0, wall) * smoothstep(0.25, 0.55, layers(p * 0.16));
        let open_land = mix(grassy.color, earth.color, bare);
        lean = mix(grassy.slope, earth.slope, bare) * 0.6;
        // Sand that the wind and the carts leave on the blocks.
        let dust = smoothstep(0.48, 0.78, layers(p * 0.21)) * 0.65;
        var paved = mix(blocks.color * (0.8 + 0.4 * layers(p * 0.4)), earth.color * 0.8, dust);
        var tilt = mix(blocks.slope, earth.slope * 0.5, dust);
        paved = mix(paved, planks.color * 0.9, walk_edge);
        tilt = mix(tilt, planks.slope * 0.7, walk_edge);
        let kerb = stuffed(STONE, p * 0.5, 0.833, right * 0.5, down * 0.5).color;
        paved = mix(paved, kerb * 1.1, curb);
        paved *= 1.0 - 0.5 * smoothstep(0.6, 0.05, abs(wall - 3.65)) * step(3.3, wall);
        let on_street = street * smoothstep(-2.0, 0.0, wall);
        real = mix(open_land * broad, paved, on_street);
        lean = mix(lean, tilt, on_street);
    }

    // A modern map or a picture from the air lies on the ground as it is, with some grain.
    let as_printed = textureSample(sheet, soft, uv).rgb * 0.62 * (0.86 + 0.28 * small) * mix(1.0, 0.86 + 0.28 * blades, fine);
    real = mix(real, as_printed, scene.foot.w);

    // From high above the figure, the ground is the map itself. Who stands on a hill sees land, as
    // the printed lines of heights would look like roads there.
    let risen = smoothstep(90.0, 420.0, -scene.foot.y);
    let flying = smoothstep(220.0, 800.0, scene.eye.y - in.at.y) * risen;
    let drawn = max(smoothstep(300.0, 1600.0, far) * 0.85 * risen, flying);
    var color = mix(real, print * vec3f(0.62, 0.60, 0.56), drawn);

    // Close to walls less of the sky is open.
    let hidden = mix(1.0, mix(0.48, 1.0, smoothstep(-1.0, 9.0, wall)), scene.near.w * (1.0 - flying * 0.6));
    let bumps = vec2f(noise(p * 9.0) - 0.5, noise(p * 9.0 + 31.0) - 0.5) * 0.25 * fine * (1.0 - drawn);
    let leaning = select(bumps, lean * 1.1 * (1.0 - drawn) * (1.0 - scene.foot.w), dressed());
    normal = normalize(normal + vec3f(leaning.x, 0.0, leaning.y));
    let open = light.z * shaded(in.at, normal);
    var out_color = color * lit(normal, in.at, open, hidden);

    let wet = (1.0 - light.w) * rise;
    if (wet > 0.01) {
        let way = normalize(in.at - scene.eye.xyz);
        let t = scene.eye.w;
        let calm = exp(-far / 1800.0);
        let a = vec2f(noise(p * 0.09 + vec2f(t * 0.5, t * 0.2)), noise(p * 0.09 + vec2f(7.0 - t * 0.3, t * 0.4))) - 0.5;
        let b = vec2f(noise(p * 0.31 - vec2f(t * 0.6, t * 0.9)), noise(p * 0.31 + vec2f(t * 0.8, 3.0))) - 0.5;
        let c = vec2f(noise(p * 1.1 + vec2f(t * 1.4, 0.0)), noise(p * 1.1 - vec2f(0.0, t * 1.2))) - 0.5;
        let waves = (a * 0.20 + b * 0.24 + c * 0.16 * exp(-far / 250.0)) * (0.16 + 0.84 * calm);
        let top = normalize(vec3f(waves.x, 1.0, waves.y));
        let mirror = reflect(way, top);
        let glance = 0.025 + 0.975 * pow(1.0 - max(dot(-way, top), 0.0), 5.0);
        let above = sky(normalize(vec3f(mirror.x, abs(mirror.y) + 0.02, mirror.z)));
        // The map's own lines shine through the water.
        let deep = mix(vec3f(0.030, 0.125, 0.150), print * vec3f(0.20, 0.36, 0.36), 0.55 + 0.25 * flying);
        var water = mix(deep * (1.0 + light.z), above, clamp(glance, 0.0, 0.72));
        water += SUN * 2.2 * pow(max(dot(mirror, scene.sun.xyz), 0.0), 420.0) * light.z;
        out_color = mix(out_color, water, wet);
    }
    // The flat map is a sheet of paper under plain light.
    let flat_map = vec4f(pow(textureSample(sheet, soft, uv).rgb, vec3f(1.0 / 2.2)), 1.0);
    return mix(flat_map, finish(out_color, in.at), smoothstep(0.0, 0.9, rise));
}

// ---- houses

struct Wall {
    @builtin(position) spot: vec4f, @location(0) at: vec3f, @location(1) normal: vec3f,
    @location(2) own: vec2f,    // along the wall and up it, in metres
    @location(3) face: vec3f,   // the normal before the house was turned
    @location(4) pane: vec2f,   // from one side of a piece, -1, to the other, 1
    @location(5) @interpolate(flat) color: vec4f,
    @location(6) @interpolate(flat) stuff: vec3f,  // its number, the seed, the mark
    @location(7) size: vec2f,   // how long and high the piece is, in metres
}
struct HouseIn {
    @location(0) corner: vec3f, @location(1) normal: vec3f, @location(2) stuff: vec2f,
    @location(3) place: vec4f,  // x, z, foot, seed
    @location(4) turn: vec4f,   // cos, sin, stuff and gable, height in metres
    @location(5) size: vec4f,   // half its front, eaves, half its depth, colour
}
struct PieceIn {
    @location(0) corner: vec3f, @location(1) more: vec3f, @location(2) normal: vec3f,
    @location(3) own: vec2f,    // its stuff if it has one, and the turn on round ones
    @location(4) at: vec4f,     // x, above the street, z, the street
    @location(5) half: vec4f,   // and the stuff, with the taper behind the point
    @location(6) middle: vec2f, // from the middle of the building
    @location(7) turn: vec4u,   // cos, sin, seed, colour of its trim
    @location(8) color: vec4f,
}
struct Shape { at: vec3f, normal: vec3f, turned: vec3f, local: vec3f, face: vec3f }

fn shape(in: PieceIn) -> Shape {
    let taper = fract(in.half.w) / 0.99;
    let c = f32(in.turn.x) / 32767.0 - 1.0; let s = f32(in.turn.y) / 32767.0 - 1.0;
    var p = in.corner * in.half.xyz;
    // The arch of an opening is round, however high the opening is.
    if (in.corner.y < -2.5) { p.y = in.half.y - in.half.x * (4.0 + in.corner.y); }
    let shrink = 1.0 - taper * clamp(in.corner.y * 0.5 + 0.5, 0.0, 1.0);
    p = vec3f(p.x * shrink, p.y, p.z * shrink) + in.more;
    var n = in.normal;
    if (dot(n, n) > 0.95) { n = normalize(n / in.half.xyz); }
    if (abs(n.y) < 0.6) { n.y += taper * (abs(n.x) * in.half.x + abs(n.z) * in.half.z) / (2.0 * in.half.y); }
    n = normalize(n);
    var out: Shape;
    out.local = p; out.face = n;
    out.normal = vec3f(n.x * c - n.z * s, n.y, n.x * s + n.z * c);
    let own = in.at.y + p.y;
    let up = select(own * scene.near.w, own, own < 0.0);
    out.at = vec3f(in.at.x, in.at.w * scene.more.x * scene.sun.w + up, in.at.z) - scene.eye.xyz
        + vec3f(p.x * c - p.z * s, 0.0, p.x * s + p.z * c);
    return out;
}
@vertex fn piece(in: PieceIn) -> Wall {
    let it = shape(in);
    var out: Wall;
    out.at = it.at + scene.eye.xyz;
    out.spot = scene.view * vec4f(it.at, 1.0);
    out.normal = it.normal;
    out.face = it.face;
    let n = it.face;
    let own = vec3f(it.local.x + in.middle.x, in.at.y + it.local.y, it.local.z + in.middle.y);
    let flat_way = vec2f(n.z, -n.x) / max(length(n.xz), 0.001);
    if (abs(n.y) > 0.97) {
        out.own = own.xz;
    } else if (in.own.y > 0.0) {
        out.own = vec2f((in.own.y - 1.0) * in.half.x, own.y / max(length(n.xz), 0.2));
    } else {
        out.own = vec2f(dot(own.xz, flat_way), own.y / max(length(n.xz), 0.2));
    }
    out.pane = vec2f(dot(in.corner.xz, vec2f(in.normal.z, -in.normal.x)), in.corner.y);
    out.size = vec2f(2.0 * mix(in.half.z, in.half.x, abs(n.z)), 2.0 * in.half.y);
    let t = in.turn.w;
    let trim = vec3f(f32(t >> 11u) / 31.0, f32((t >> 5u) & 63u) / 63.0, f32(t & 31u) / 31.0);
    let is_own = in.own.x < 0.0;
    let color = select(trim, in.color.rgb, is_own);
    out.color = vec4f(color * color, 0.0);
    out.stuff = vec3f(select(in.own.x, floor(in.half.w), is_own), f32(in.turn.z) / 65535.0, round(in.color.a * 255.0));
    return out;
}
@vertex fn piece_shadow(in: PieceIn) -> @builtin(position) vec4f {
    return scene.shade[i32(scene.more.w)] * vec4f(shape(in).at + scene.eye.xyz, 1.0);
}
// From afar: a plain body, with the windows painted on.
@vertex fn far_house(in: HouseIn) -> Wall {
    let gable = in.turn.z % 2.0 > 0.5;
    let up = select(select(in.turn.w, in.size.y, in.corner.y < 1.5), -7.0, in.corner.y < 0.5);
    let own = vec3f(in.corner.x * in.size.x, up, in.corner.z * in.size.z);
    let c = in.turn.x; let s = in.turn.y;
    var n = in.normal;
    if (n.y > 0.3) {
        n = select(vec3f(0.0, 1.0, 0.0), normalize(vec3f(n.x * (in.turn.w - in.size.y), in.size.x, 0.0)), gable);
    }
    let high = select(up * scene.near.w, up, up < 0.0);
    let near = vec3f(in.place.x, in.place.z * scene.more.x * scene.sun.w + high, in.place.y) - scene.eye.xyz
        + vec3f(own.x * c - own.z * s, 0.0, own.x * s + own.z * c);
    var out: Wall;
    out.at = near + scene.eye.xyz;
    out.spot = scene.view * vec4f(near, 1.0);
    out.normal = vec3f(n.x * c - n.z * s, n.y, n.x * s + n.z * c);
    out.face = n;
    out.own = vec2f(select(own.z, own.x, abs(n.z) > 0.5), up);
    out.pane = vec2f(0.0);
    out.size = vec2f(1.0);
    let packed = u32(in.size.w);
    let color = vec3f(f32(packed >> 16u), f32((packed >> 8u) & 255u), f32(packed & 255u)) / 255.0;
    out.color = vec4f(color * color, 1.0);
    out.stuff = vec3f(select(floor(in.turn.z * 0.5), 9.0, n.y > 0.3), in.place.w, 0.0);
    return out;
}

// A wall without a repeat that one can see: each row of boards or shingles is moved by its own luck.
fn rowed(layer: i32, at: vec2f, high: f32, row: f32, right: vec2f, down: vec2f) -> Stuffed {
    let n = floor(at.y / row);
    let a = stuffed(layer, vec2f(at.x + hash(vec2f(n, 3.7)) * 11.0, at.y), high, right, down);
    return a;
}

// Redwood that nobody painted: brown when it is new, and silver after some winters.
fn weathered(own: vec2f, seed: f32) -> vec3f {
    let board = hash(vec2f(floor(own.y / 0.14), floor(own.x / 3.9 + hash(vec2f(floor(own.y / 0.14), 1.0)) * 5.0)));
    let age = clamp(0.25 + 0.75 * fract(seed * 7.9) + 0.35 * (board - 0.5), 0.0, 1.0);
    return mix(vec3f(0.165, 0.098, 0.060), vec3f(0.235, 0.215, 0.185), age) * (0.82 + 0.36 * board);
}

// How much paint a letter has here. at goes from 0 to 1 over the picture.
fn inked(at: vec2f, layer: i32, right: vec2f, down: vec2f) -> f32 {
    return textureSampleGrad(letters, soft, clamp(at, vec2f(0.0), vec2f(1.0)), layer, right, down).r;
}

// Bills pasted over each other, each a sheet of 71 by 106 centimetres.
fn pasted(at: vec2f, half: vec2f, seed: f32, right: vec2f, down: vec2f) -> vec4f {
    let paper = vec2f(0.71, 1.06);
    var out = vec4f(0.0);
    for (var layer = 0; layer < 4; layer++) {
        let l = f32(layer);
        let shift = vec2f(hash(vec2f(seed * 71.0, l)), 0.35 * hash(vec2f(seed * 37.0, l + 4.0))) * paper;
        let cell = (at + half + shift) / paper;
        let n = floor(cell);
        let luck = hash(n + vec2f(seed * 53.0, l * 17.0));
        // Whole sheets only, and some are gone.
        let low = n * paper - half - shift;
        if (any(low < -half - 0.01) || any(low + paper > half + 0.01) || luck < 0.16) { continue; }
        let lean = (luck - 0.5) * 0.05;
        let on = (fract(cell) - 0.5) * mat2x2f(1.0, lean, -lean, 1.0);
        let torn = 0.47 + 0.02 * noise(at * 9.0 + luck * 30.0) - 0.35 * max(0.0, fract(luck * 31.0) - 0.8) * step(0.0, on.y);
        if (abs(on.x) > 0.475 || abs(on.y) > torn) { continue; }
        let tint = fract(luck * 17.0);
        var sheet = select(vec3f(0.56, 0.50, 0.37), vec3f(0.60, 0.43, 0.20), tint > 0.72);
        sheet = select(sheet, vec3f(0.47, 0.20, 0.14), tint > 0.9);
        let ink = select(vec3f(0.05, 0.045, 0.04), vec3f(0.30, 0.05, 0.035), fract(luck * 7.0) > 0.66);
        let uv = vec2f(on.x / 0.95 + 0.5, 0.5 - on.y / 0.95);
        if (scene.words.y > 0.5 && fract(luck * 43.0) < 0.62) {
            let n = floor(fract(luck * 67.0) * 8.0);
            let corner = vec2f(n % 4.0, floor(n / 4.0));
            let scale = vec2f(0.25, 0.5) / 0.95 / paper;
            let found = textureSampleGrad(posters, soft, (corner + clamp(uv, vec2f(0.01), vec2f(0.99))) * vec2f(0.25, 0.5),
                right * scale * vec2f(1.0, -1.0), down * scale * vec2f(1.0, -1.0)).rgb;
            let faded = mix(found, vec3f(bright(found)) * vec3f(1.0, 0.95, 0.85) + 0.05, 0.25);
            out = vec4f(faded * (0.72 + 0.38 * noise(at * 3.0 + luck * 9.0)), 1.0);
            continue;
        }
        // The words above, and below them either small print or large words again.
        let all = max(scene.words.x, 1.0);
        let scale = vec2f(1.0 / 0.95) / paper;
        let which = i32(floor(fract(luck * 91.0) * all));
        let first = vec2f(uv.x, (uv.y - 0.04) / 0.36);
        var words = 0.0;
        let r = right * scale; let d = down * scale;
        if (first.y > 0.0 && first.y < 1.0) {
            words = inked(first, which, r * vec2f(1.0, 2.8), d * vec2f(1.0, 2.8));
        } else if (uv.y > 0.44) {
            let rows = (uv.y - 0.44) / 0.5 * 16.0;
            let row = floor(rows);
            let wide = 0.24 + 0.18 * hash(vec2f(row, luck * 40.0));
            let letters_like = step(0.3, fract(uv.x * (44.0 + 16.0 * hash(vec2f(row, luck))) + row * 0.37));
            let sharp = 1.0 - smoothstep(0.02, 0.07, length(r) + length(d));
            words = step(0.35, fract(rows)) * step(abs(uv.x - 0.5), wide) * mix(0.45, letters_like, sharp) * step(rows, 16.0);
        }
        let age = 0.72 + 0.38 * noise(at * 3.0 + luck * 9.0);
        out = vec4f(mix(sheet, ink, words * 0.9) * age, 1.0);
    }
    return out;
}

@fragment fn paint_house(in: Wall) -> @location(0) vec4f {
    let way = normalize(in.at - scene.eye.xyz);
    var normal = normalize(in.normal);
    let behind = dot(normal, way) > 0.0;
    if (behind) { normal = -normal; }
    let far = distance(in.at, scene.eye.xyz);
    let fine = exp(-far / 22.0);
    let stuff = i32(in.stuff.x + 0.5);
    let seed = in.stuff.y;
    let mark = i32(in.stuff.z + 0.5);
    let from_afar = in.color.a > 0.5;
    var color = in.color.rgb;
    var shine = 0.0;
    let up = in.own.y;
    // Every house has its own piece of each picture.
    let own = vec2f(in.own.x + seed * 97.0, -up);
    let broad = layers(vec2f(own.x * 0.35, up * 0.22) + seed * 50.0);
    let dirt = 0.80 + 0.34 * broad;

    // Which picture of a material it has, and how large that lies there.
    var layer = BOARDS; var at = own; var row = 0.14; var high = 1.0;
    let bare = mark == 1 && abs(in.face.x) > 0.7;
    if (stuff == 1 || stuff == 4) { at = own * 0.05 + vec2f(0.0, floor(fract(seed * 5.0) * 16.0) * 0.14 + 0.08); row = 99.0; }
    if (stuff == 3 || stuff == 16) { layer = ROOF; at = own * 1.5; row = 0.182; high = 0.867; }
    if (stuff == 5) { layer = BRICK; row = 99.0; high = 0.93; }
    if (stuff == 6 || stuff == 11) { layer = STONE; row = 99.0; high = 0.833; }
    if (stuff == 8 || stuff == 12) { layer = EARTH; row = 99.0; }
    if (stuff == 13) { layer = GRASS; row = 99.0; }
    if (stuff == 15) { layer = SHOP; at = vec2f(own.x, 3.9 - up); row = 99.0; high = 0.5; }
    // What a painted advertisement is on shows through.
    if (stuff == 21 && mark > 127) { layer = BRICK; row = 99.0; high = 0.93; }
    let face_at = vec2f(in.pane.x * 0.5 + 0.5, 0.5 - in.pane.y * 0.5);
    let face_right = dpdx(face_at); let face_down = dpdy(face_at);
    let wall_right = dpdx(in.pane * in.size * 0.5); let wall_down = dpdy(in.pane * in.size * 0.5);
    let found = rowed(layer, at, high, row, dpdx(at), dpdy(at));
    let has = dressed();
    let wear = select(vec3f(1.0), found.color / max(scene.stuffs[layer].rgb, vec3f(0.01)), has);
    var lean = select(vec2f(0.0), found.slope, has);

    switch stuff {
        case 0, 16: {
            color = color * mix(vec3f(1.0), wear, 0.85);
            if (!has) {
                let board = fract(up / 0.14);
                let thin = 1.0 - smoothstep(0.15, 0.5, fwidth(up / 0.14));
                color *= mix(0.97, 0.72 + 0.34 * smoothstep(0.0, 0.16, board), thin);
            }
            if (bare) { color = weathered(own, seed) * mix(vec3f(1.0), wear, 0.9); }
            color = mix(vec3f(bright(color)), color, 0.86);
            // Paint goes first where rain runs down.
            let run = noise(vec2f(own.x * 2.6, up * 0.16 + seed * 30.0));
            color = mix(color, vec3f(0.20, 0.165, 0.125) * bright(wear), smoothstep(0.66, 0.92, run) * 0.45);
        }
        case 1, 4: { color *= 0.40 + 0.60 * bright(wear); shine = select(0.0, 0.2, stuff == 4); }
        case 2: {
            // Curtains, more or less open, with folds.
            let window = floor(up / 3.4) * 7.0 + floor(in.at.x / 1.3) * 3.0 + floor(in.at.z / 1.3);
            let parted = 0.25 + 0.95 * fract(hash(vec2f(seed * 91.0, window)) * 7.3);
            let edge = abs(in.pane.x) + 0.05 * sin(up * 2.1 + seed * 40.0);
            let fold = 0.72 + 0.28 * sin(in.pane.x * 26.0 + seed * 20.0);
            let lace = mix(vec3f(0.44, 0.41, 0.34), vec3f(0.36, 0.30, 0.20), fract(seed * 12.9));
            color = mix(vec3f(0.016, 0.017, 0.019), lace * 0.42 * fold, smoothstep(parted - 0.03, parted + 0.03, edge));
            shine = 1.0;
        }
        case 3: { color *= mix(vec3f(1.0), wear, 0.9) * (0.85 + 0.3 * fract(seed * 7.9)); }
        case 5: {
            // Coal smoke has taken the bright red from old bricks.
            color = mix(vec3f(bright(color)) * vec3f(1.05, 0.95, 0.85), color, 0.75) * mix(vec3f(1.0), wear, 0.9);
            if (!has) {
                let line = floor(up / 0.075);
                let b = vec2f(own.x / 0.215 + 0.5 * (line % 2.0), up / 0.075);
                let e = abs(fract(b) - 0.5);
                color *= 1.0 - 0.35 * fine * max(smoothstep(0.455, 0.485, e.x), smoothstep(0.38, 0.45, e.y));
            }
        }
        case 6: { color *= mix(vec3f(1.0), wear, 0.9); }
        case 7: { color = mix(weathered(own, seed), color, 0.35) * mix(vec3f(1.0), wear, 0.9); }
        case 8: { color *= 0.75 + 0.35 * bright(wear); }
        case 10: {
            let rust = smoothstep(0.55, 0.8, layers(own * 1.3 + seed * 9.0));
            color = mix(color, vec3f(0.17, 0.085, 0.045), rust * 0.6);
            shine = 0.10;
        }
        case 11: {
            color *= 0.88 + 0.24 * layers(own * 2.0);
            let crack = abs(noise(own * vec2f(0.9, 0.7) + seed * 11.0) - 0.5);
            color *= 1.0 - 0.3 * smoothstep(0.012, 0.0, crack) * fine;
            lean *= 0.15;
        }
        case 12, 13: { color = select(color, found.color, has); }
        case 15: { color = select(vec3f(0.03), found.color * 0.55, has); shine = 1.0; }
        case 14: {
            // Four signs are on a picture.
            let row = f32(mark % 4);
            let words = inked(vec2f(face_at.x, (clamp(face_at.y, 0.04, 0.96) + row) * 0.25), i32(scene.words.x) + mark / 4,
                face_right * vec2f(1.0, 0.25), face_down * vec2f(1.0, 0.25));
            let board = mix(vec3f(0.045, 0.04, 0.035), vec3f(0.05, 0.075, 0.055), step(0.5, fract(seed * 13.0)));
            let turned = fract(seed * 29.0) > 0.6;
            color = mix(select(board, color, turned), select(color, board, turned), words) * (0.75 + 0.35 * bright(wear));
            lean = vec2f(0.0);
        }
        case 21: {
            // Paint that sun and rain have been at, thinner where the boards meet.
            let words = inked(face_at, mark & 127, face_right, face_down);
            let light_ground = bright(color) > 0.2;
            let letter = select(vec3f(0.62, 0.57, 0.45), select(vec3f(0.06, 0.07, 0.10), vec3f(0.28, 0.05, 0.035), fract(seed * 23.0) > 0.6), light_ground);
            color = mix(color, letter, words);
            let worn = smoothstep(0.35, 0.85, broad * 0.75 + 0.35 * bright(wear) - 0.1 + 0.2 * (fract(seed * 41.0) - 0.5));
            color = mix(vec3f(0.20, 0.17, 0.135), color, 0.35 + 0.65 * worn) * mix(vec3f(1.0), wear, 0.8);
        }
        case 20: {
            let bill = pasted(in.pane * in.size * 0.5, in.size * 0.5, seed, wall_right, wall_down);
            if (bill.a < 0.5 || behind) { discard; }
            color = bill.rgb;
            lean *= 0.3;
        }
        case 17: { color *= 0.16; }
        case 18: {
            let stripe = step(0.5, fract(in.own.x / 0.62));
            if (mark != 2) { color = mix(color, vec3f(0.52, 0.48, 0.38), stripe); }
            if (mark == 2) {
                // The flag of the United States.
                let p = in.pane * 0.5 + 0.5;
                let x = select(p.x, 1.0 - p.x, in.face.z > 0.0);
                color = mix(vec3f(0.35, 0.03, 0.04), vec3f(0.55, 0.53, 0.47), step(0.5, fract((1.0 - p.y) * 6.5)));
                if (x > 0.6 && p.y > 0.46) { color = vec3f(0.025, 0.035, 0.10) + 0.25 * step(length(fract(vec2f(x * 20.0, p.y * 11.0)) - 0.5), 0.2); }
            }
            color *= 0.82 + 0.25 * layers(own * 3.0);
        }
        case 19: {
            // The face of a clock, at ten past ten.
            let p = in.pane; let r = length(p);
            let turn = atan2(p.x, p.y);
            let hour = abs(fract(turn / 0.5235988 + 0.5) - 0.5);
            var ink = step(0.72, r) * step(r, 0.88) * step(hour, 0.09) + step(0.93, r);
            let a = vec2f(sin(1.05), cos(1.05)); let b = vec2f(sin(-0.99), cos(-0.99));
            ink += step(abs(p.x * a.y - p.y * a.x), 0.03) * step(0.0, dot(p, a)) * step(r, 0.78);
            ink += step(abs(p.x * b.y - p.y * b.x), 0.045) * step(0.0, dot(p, b)) * step(r, 0.5);
            color = mix(color, vec3f(0.02), min(ink, 1.0));
        }
        default: {}
    }
    if (from_afar) {
        // Rows of windows, as a plain body has none.
        color = in.color.rgb * 0.95;
        if (stuff == 9) {
            color = vec3f(0.17, 0.155, 0.14) * (0.75 + 0.5 * fract(seed * 7.9));
        } else if (abs(in.face.z) > 0.5 && up > 0.8) {
            let f = abs(fract(vec2f(in.own.x / 2.0 + 0.5, up / 3.6)) - 0.5);
            let grain = smoothstep(1.2, 0.3, fwidth(up));
            color = mix(color, vec3f(0.5, 0.48, 0.43), step(f.x, 0.31) * step(f.y, 0.33) * 0.8 * grain);
            color = mix(color, vec3f(0.05, 0.06, 0.075), step(f.x, 0.24) * step(f.y, 0.28) * grain);
        }
        lean = vec2f(0.0);
        shine = 0.0;
    } else if (stuff != 1 && stuff != 2 && stuff != 4 && stuff != 15) {
        var across = normalize(cross(normal, vec3f(0.0, 1.0, 0.0)) + vec3f(1e-4, 0.0, 0.0));
        if (dot(across, dpdx(in.at)) * dpdx(own.x) + dot(across, dpdy(in.at)) * dpdy(own.x) < 0.0) { across = -across; }
        normal = normalize(normal + (across * lean.x - vec3f(0.0, lean.y, 0.0)) * 0.55 * fine);
    }
    color *= dirt;
    // Streets splash the foot of a wall.
    color *= mix(0.72, 1.0, smoothstep(0.0, 1.1, up + 0.4 * broad));
    let hidden = mix(0.50, 1.0, smoothstep(-0.5, 9.0, up));
    let open = light_at(in.at.xz).z * shaded(in.at, normal);
    var out_color = color * lit(normal, in.at, open, hidden);
    if (shine > 0.0) {
        let mirror = reflect(way, normal);
        let glance = 0.06 + 0.94 * pow(1.0 - max(dot(-way, normal), 0.0), 5.0);
        // Below the horizon it is the houses across the street.
        let other = mix(vec3f(0.16, 0.14, 0.115), sky(vec3f(mirror.x, abs(mirror.y), mirror.z)), smoothstep(0.02, 0.38, mirror.y));
        out_color = mix(out_color, other, glance * shine);
        out_color += SUN * pow(max(dot(mirror, scene.sun.xyz), 0.0), 300.0) * open * shine;
    }
    return finish(out_color, in.at);
}

// ---- the figure

struct Skin { @builtin(position) spot: vec4f, @location(0) at: vec3f, @location(1) normal: vec3f, @location(2) color: vec4f }

@vertex fn body(@location(0) at: vec3f, @location(1) normal: vec3f, @location(2) color: vec4f) -> Skin {
    var out: Skin;
    let near = at + scene.foot.xyz;
    out.at = near + scene.eye.xyz; out.normal = normal; out.color = color;
    out.spot = scene.view * vec4f(near, 1.0);
    return out;
}
@vertex fn body_shadow(@location(0) at: vec3f) -> @builtin(position) vec4f {
    return scene.shade[i32(scene.more.w)] * vec4f(at + scene.foot.xyz + scene.eye.xyz, 1.0);
}
@fragment fn paint_body(in: Skin) -> @location(0) vec4f {
    let way = normalize(in.at - scene.eye.xyz);
    var n = normalize(in.normal);
    if (dot(n, way) > 0.0) { n = normalize(n - way * dot(n, way) * 1.05); }
    let open = light_at(in.at.xz).z * shaded(in.at, n);
    let round = pow(1.0 - max(dot(-way, n), 0.0), 3.0);
    let cloth = 1.0 - in.color.w;
    var color = in.color.rgb * lit(n, in.at, open, 0.92);
    color += in.color.rgb * (SKY + SUN * 0.25 * open) * round * cloth * 1.2;
    let mirror = reflect(way, n);
    color += (SUN * pow(max(dot(mirror, scene.sun.xyz), 0.0), 8.0 + 60.0 * in.color.w) * open * 0.12
        + sky(vec3f(mirror.x, abs(mirror.y), mirror.z)) * (0.03 + 0.5 * round)) * in.color.w;
    return finish(color, in.at);
}

// ---- the sky

struct Air { @builtin(position) spot: vec4f, @location(0) at: vec2f }
@vertex fn air(@builtin(vertex_index) i: u32) -> Air {
    let p = vec2f(f32((i << 1u) & 2u), f32(i & 2u)) * 2.0 - 1.0;
    var out: Air;
    out.at = p;
    out.spot = vec4f(p, 1.0, 1.0);
    return out;
}
@fragment fn paint_air(in: Air) -> @location(0) vec4f {
    let far = scene.back * vec4f(in.at, 1.0, 1.0);
    let way = normalize(far.xyz / far.w);
    // Above the flat map there is no sky yet, only the table it lies on.
    return mix(encode(vec3f(0.045, 0.075, 0.095)), encode(film(sky(way))), scene.sun.w);
}
