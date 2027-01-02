// From added-up light to a finished picture: less noise, spill of the lens, film color.

struct Finish {
    size: vec2u, step: u32, level: u32,
    balance: vec3f, exposure: f32,
    shadows: vec3f, contrast: f32,
    highlights: vec3f, color: f32,
    bloom: f32, vignette: f32, grain: f32, quiet: f32,
    from_size: vec2u, to_size: vec2u,
    from_at: u32, to_at: u32, pad0: u32, pad1: u32,
}
struct Pixel { color: vec4f, half: vec4f, albedo: vec4f, normal: vec4f }
@group(0) @binding(0) var<uniform> f: Finish;
@group(0) @binding(1) var<storage, read> pixels: array<Pixel>;
@group(0) @binding(2) var<storage, read_write> clean: array<vec4f>;
@group(0) @binding(3) var<storage, read_write> spill: array<vec4f>;
@group(0) @binding(4) var<storage, read_write> picture: array<u32>;
@group(0) @binding(5) var<storage, read_write> depth: array<f32>;
@group(0) @binding(6) var<storage, read_write> calmed: array<vec4f>;

fn bright(c: vec3f) -> f32 { return dot(c, vec3f(0.2126, 0.7152, 0.0722)); }
fn place(p: vec2i) -> u32 {
    let q = vec2u(clamp(p, vec2i(0), vec2i(f.size) - 1));
    return q.y * f.size.x + q.x;
}
// Noise weighs less in bright parts, as the eye sees it.
fn eased(c: vec3f) -> vec3f { return log2(1.0 + c * 4.0); }

fn mean(i: u32) -> vec3f { return pixels[i].color.xyz / max(pixels[i].normal.w, 1.0); }

// The mean of each pixel without lone dots, and how unsure its brightness is, in eased light.
@compute @workgroup_size(8, 8)
fn unsure(@builtin(global_invocation_id) small: vec3u) {
    let id = vec3u(small.x, small.y + f.step, 0u);
    if any(id.xy >= f.size) { return; }
    let i = id.y * f.size.x + id.x;
    var sum = 0.0;
    var high = vec2f(0.0);
    var low = vec2f(1e9);
    for (var y = -1; y <= 1; y++) { for (var x = -1; x <= 1; x++) {
        let j = place(vec2i(id.xy) + vec2i(x, y));
        let p = pixels[j];
        let n = max(p.normal.w, 1.0);
        let b = bright(p.color.xyz) / n;
        // With few looks all of them can miss the same thing, so that no spread is seen.
        let v = max(p.color.w / n - b * b, b * b * 0.02) / max(n - 1.0, 1.0);
        let slope = 4.0 / (log(2.0) * (1.0 + 4.0 * b));
        sum += v * slope * slope;
        if x == 0 && y == 0 { continue; }
        if b > high.x { high = vec2f(b, high.x); } else { high.y = max(high.y, b); }
        if b < low.x { low = vec2f(b, low.x); } else { low.y = min(low.y, b); }
    } }
    let v = sum / 9.0 + 1e-7;
    var c = mean(i);
    if f.quiet > 0.0 {
        let b = max(bright(c), 1e-6);
        let doubt = smoothstep(0.02, 0.12, sqrt(v)) * min(f.quiet * 1.6, 1.0);
        c *= mix(1.0, clamp(b, low.y * 0.9, high.y * 1.1 + 1e-4) / b, doubt);
    }
    calmed[i] = vec4f(c, v);
    depth[i] = pixels[i].albedo.w / max(pixels[i].normal.w, 1.0);
}

@compute @workgroup_size(8, 8)
fn quiet(@builtin(global_invocation_id) small: vec3u) {
    let id = vec2u(small.x, small.y + f.step);
    if any(id >= f.size) { return; }
    let at = vec2i(id);
    let i = id.y * f.size.x + id.x;
    let c = calmed[i].xyz;
    // Nothing to do where the light is sure already.
    if f.quiet <= 0.0 || calmed[i].w < 2e-6 { clean[i] = vec4f(c, 1.0); return; }
    let n = max(pixels[i].normal.w, 1.0);
    let my_albedo = pixels[i].albedo.xyz / n;
    let my_normal = pixels[i].normal.xyz / n;
    var mine: array<vec4f, 5>;
    for (var k = 0; k < 5; k++) {
        mine[k] = calmed[place(at + cross5(k))];
        mine[k] = vec4f(eased(mine[k].xyz), mine[k].w);
    }
    var sum = c * 1e-3;
    var all = 1e-3;
    for (var y = -6; y <= 6; y++) { for (var x = -6; x <= 6; x++) {
        let q = at + vec2i(x, y);
        if any(q < vec2i(0)) || any(q >= vec2i(f.size)) { continue; }
        let j = place(q);
        let m = max(pixels[j].normal.w, 1.0);
        let da = pixels[j].albedo.xyz / m - my_albedo;
        let dn = pixels[j].normal.xyz / m - my_normal;
        // Few looks leave the guides unsure too.
        let guide = (dot(da, da) / 0.0012 + dot(dn, dn) / 0.02) * (n / (n + 24.0));
        if guide > 6.0 { continue; }
        var far = 0.0;
        for (var k = 0; k < 5; k++) {
            let b = calmed[place(q + cross5(k))];
            let d = mine[k].xyz - eased(b.xyz);
            let va = mine[k].w;
            far += (dot(d, d) / 3.0 - (va + min(va, b.w))) / (1e-6 + f.quiet * f.quiet * (va + b.w));
        }
        let w = exp(-max(far / 5.0, 0.0) - guide * 0.5);
        sum += calmed[j].xyz * w;
        all += w;
    } }
    clean[i] = vec4f(sum / all, 1.0);
}
fn cross5(k: i32) -> vec2i {
    return vec2i(select(0, select(1, -1, k == 1), k == 1 || k == 2), select(0, select(1, -1, k == 3), k > 2));
}

// Smaller and smaller pictures, then back up: light that spills over.
@compute @workgroup_size(8, 8)
fn smaller(@builtin(global_invocation_id) id: vec3u) {
    if any(id.xy >= f.to_size) { return; }
    var sum = vec3f(0.0);
    for (var y = 0u; y < 4u; y++) { for (var x = 0u; x < 4u; x++) {
        let q = clamp(vec2i(id.xy * 2u) + vec2i(i32(x), i32(y)) - 1, vec2i(0), vec2i(f.from_size) - 1);
        let j = u32(q.y) * f.from_size.x + u32(q.x);
        let w = select(1.0, 3.0, x == 1u || x == 2u) * select(1.0, 3.0, y == 1u || y == 2u) / 64.0;
        if f.level == 0u { sum += min(clean[j].xyz, vec3f(60.0)) * w; } else { sum += spill[f.from_at + j].xyz * w; }
    } }
    spill[f.to_at + id.y * f.to_size.x + id.x] = vec4f(sum, 1.0);
}
fn soft(at: vec2f, size: vec2u, start: u32) -> vec3f {
    let p = at * vec2f(size) - 0.5;
    let i = floor(p);
    let w = p - i;
    var c: array<vec3f, 4>;
    for (var k = 0u; k < 4u; k++) {
        let q = clamp(vec2i(i) + vec2i(i32(k & 1u), i32(k >> 1u)), vec2i(0), vec2i(size) - 1);
        c[k] = spill[start + u32(q.y) * size.x + u32(q.x)].xyz;
    }
    return mix(mix(c[0], c[1], w.x), mix(c[2], c[3], w.x), w.y);
}
@compute @workgroup_size(8, 8)
fn larger(@builtin(global_invocation_id) id: vec3u) {
    if any(id.xy >= f.to_size) { return; }
    let at = (vec2f(id.xy) + 0.5) / vec2f(f.to_size);
    let s = 0.75 / vec2f(f.from_size);
    let c = (soft(at + s, f.from_size, f.from_at) + soft(at - s, f.from_size, f.from_at)
        + soft(at + s * vec2f(1.0, -1.0), f.from_size, f.from_at) + soft(at + s * vec2f(-1.0, 1.0), f.from_size, f.from_at)) * 0.25;
    let i = f.to_at + id.y * f.to_size.x + id.x;
    spill[i] = vec4f(spill[i].xyz * 0.45 + c * 0.55, 1.0);
}

// Light to film: colors lean together before they get too bright, so that nothing burns out hard.
fn film(c: vec3f) -> vec3f {
    let together = mat3x3f(
        vec3f(0.856627, 0.137319, 0.111898), vec3f(0.095121, 0.761242, 0.076799), vec3f(0.048252, 0.101439, 0.811303));
    let apart = mat3x3f(
        vec3f(1.127100, -0.141330, -0.141330), vec3f(-0.110607, 1.157824, -0.110607), vec3f(-0.016493, -0.016493, 1.251937));
    let x = clamp((log2(max(together * c, vec3f(1e-10))) + 12.47393) / 16.5, vec3f(0.0), vec3f(1.0));
    // A soft S through middle grey.
    let middle = 0.606;
    let out = 0.463;
    let slope = 2.35 * f.contrast;
    var y: vec3f;
    for (var i = 0; i < 3; i++) {
        let d = x[i] - middle;
        let room = select(1.0 - out, out, d < 0.0);
        let span = select(1.0 - middle, middle, d < 0.0);
        let k = slope * abs(d) / room;
        let most = slope * span / room;
        let p = select(3.1, 2.9, d < 0.0);
        let scale = pow(1.0 / (1.0 - pow(most, -p)), 1.0 / p);
        y[i] = out + sign(d) * room * k / pow(1.0 + pow(k / scale, p), 1.0 / p);
    }
    let b = bright(y);
    y = max(vec3f(b) + (y - b) * 1.16 * f.color, vec3f(0.0));
    return clamp(apart * pow(y, vec3f(2.2)), vec3f(0.0), vec3f(1.0));
}
fn chance(p: vec2u) -> f32 {
    var x = p.x * 1973u + p.y * 9277u + 26699u;
    x = (x ^ (x >> 15u)) * 0x2c1b3c6du;
    x = (x ^ (x >> 12u)) * 0x297a2d39u;
    return f32((x ^ (x >> 15u)) >> 8u) / 16777216.0;
}
@compute @workgroup_size(8, 8)
fn develop(@builtin(global_invocation_id) small: vec3u) {
    let id = vec3u(small.x, small.y + f.step, 0u);
    if any(id.xy >= f.size) { return; }
    let i = id.y * f.size.x + id.x;
    let at = (vec2f(id.xy) + 0.5) / vec2f(f.size);
    var c = clean[i].xyz;
    c = mix(c, soft(at, f.to_size, 0u), f.bloom);
    let r = (at - 0.5) * vec2f(1.0, 0.8);
    c *= 1.0 - f.vignette * smoothstep(0.05, 0.5, dot(r, r) * 1.5);
    c *= f.balance * exp2(f.exposure);
    let b = bright(c);
    c += f.shadows * b / (1.0 + b * 8.0) + f.highlights * b * b / (1.0 + b);
    c = film(max(c, vec3f(0.0)));
    c = select(1.055 * pow(c, vec3f(1.0 / 2.4)) - 0.055, c * 12.92, c <= vec3f(0.0031308));
    c += (chance(id.xy) + chance(id.yx + 91u) - 1.0) * (f.grain * (1.0 - bright(c) * 0.6) + 0.5 / 255.0);
    picture[i] = pack4x8unorm(vec4f(clamp(c, vec3f(0.0), vec3f(1.0)), 1.0));
}
