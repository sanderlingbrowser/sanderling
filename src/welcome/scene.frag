// A place, seen by somebody who stands in it. Nothing here is a picture: the sky, the mountains, the
// water and the ground are worked out for each pixel from a description, see `Scene::numbers`.
//
// DETAIL goes before this: 2 for fast graphics cards, 1 for others, 0 for a still picture drawn by
// the processor. With LAND, only the mountains are drawn, once for each scene: nothing in them moves,
// so they can take as long as they like.

uniform vec2 size;      // of the scene, in pixels
uniform float time;     // goes at the pace of the mood
uniform vec4 look[21];   // see `Weather::numbers`

#ifndef LAND
uniform sampler2D land;
#endif

out vec4 color;

#define HIGH look[0].rgb
#define LOW look[1].rgb
#define SUN look[2].rgb
#define CLOUD look[3].rgb
#define DEEP look[4].rgb
#define SHALLOW look[5].rgb
#define SAND look[6].rgb
#define HILLS look[7].rgb
#define COVER look[0].a
#define STARS look[1].a
#define SUN_SIZE look[2].a
#define RAIN look[3].a
#define SWELL look[4].a
#define GLOW look[5].a
#define MIST look[6].a
#define TIDE look[7].a
#define SUN_PLACE look[8].xy
#define RAYS look[8].z
// 0 is the sun, a half is the full moon, and 1 a crescent.
#define MOON look[8].w

// The land far away: how high, how steep and rocky, how much in steps as in a desert, and the snow,
// which also lies on the ground.
#define PEAKS look[9].x
#define ROUGH look[9].y
#define STEPPED look[9].z
#define SNOW look[9].w
// How far away the water begins: 0 is at the feet, 1 is nowhere.
#define DRY look[10].x
#define MEADOW look[10].y
#define FLOWERS look[10].z
#define TREES look[10].w
// 0 are pines, 1 are round ones.
#define LEAVES look[11].x
#define CITY look[11].y
#define SNOWFALL look[11].z
#define SPARKS look[11].w
// Three streaks of light or smoke, such as what a rocket leaves behind, a beam or a falling star: from
// where to where, how wide at both ends, how torn, how much is smoke, and the colour and its strength.
#define FROM(i) look[12 + 3 * (i)]
#define SHAPE(i) look[13 + 3 * (i)]
#define TINT(i) look[14 + 3 * (i)]

const float HORIZON = 0.40;
// How far apart rays are at a distance of 1, and how high the eyes are.
const float WIDE = 1.25;
const float EYES = 0.525;

float hash(vec2 p) {
    vec3 q = fract(vec3(p.xyx) * 0.1031);
    q += dot(q, q.yzx + 33.33);
    return fract((q.x + q.y) * q.z);
}

vec2 hash2(vec2 p) {
    vec3 q = fract(vec3(p.xyx) * vec3(0.1031, 0.1030, 0.0973));
    q += dot(q, q.yzx + 33.33);
    return fract((q.xx + q.yz) * q.zy);
}

float noise(vec2 p) {
    vec2 cell = floor(p), f = fract(p);
    f = f * f * f * (f * (f * 6.0 - 15.0) + 10.0);
    return mix(mix(hash(cell), hash(cell + vec2(1, 0)), f.x),
               mix(hash(cell + vec2(0, 1)), hash(cell + vec2(1, 1)), f.x), f.y);
}

const mat2 TURN = mat2(1.6, 1.2, -1.2, 1.6);

float cloudy(vec2 p, int steps) {
    float sum = 0.0, part = 0.5;
    for (int i = 0; i < steps; i++) {
        sum += part * noise(p);
        p = TURN * p + 7.3;
        part *= 0.5;
    }
    return sum;
}

// The moon

// How high its ground is: bowls with a rim, large ones and many small ones.
float craters(vec2 p) {
    float sum = 0.0, part = 1.0;
    for (int i = 0; i < 4; i++) {
        vec2 cell = floor(p);
        for (int y = -1; y <= 1; y++) for (int x = -1; x <= 1; x++) {
            vec2 at = cell + vec2(x, y);
            vec2 middle = at + 0.15 + 0.7 * hash2(at + 3.7);
            float wide = 0.16 + 0.34 * hash(at + 11.0);
            float d = length(p - middle) / wide;
            float is_there = step(0.35, hash(at + 27.0));
            sum += is_there * part * wide * (smoothstep(1.0, 0.55, d) * -1.0 + 0.55 * exp(-pow((d - 1.0) * 5.0, 2.0)));
        }
        p = TURN * p * 1.02 + 4.1;
        part *= 0.52;
    }
    return sum;
}

vec3 moon(vec2 q, vec3 light) {
    vec3 n = vec3(q, sqrt(max(1.0 - dot(q, q), 0.0)));
    // Turned a little, so that the ground is not seen from above.
    vec2 ground = vec2(atan(n.x, n.z), asin(clamp(n.y, -1.0, 1.0))) * 2.1 + vec2(2.3, 5.2);
    float seas = smoothstep(0.42, 0.62, cloudy(ground * 0.9 + 0.5 * cloudy(ground * 1.7, 3), 5));
    float e = 0.02;
    float h = craters(ground);
    vec2 slope = vec2(craters(ground + vec2(e, 0.0)) - h, craters(ground + vec2(0.0, e)) - h) / e;
    vec3 bumpy = normalize(n - vec3(slope * 0.085 * (1.0 - 0.45 * seas), 0.0));
    float lit = smoothstep(-0.10, 0.85, dot(bumpy, light)) * smoothstep(-0.12, 0.25, dot(n, light));
    float ground_light = mix(1.0, 0.66, seas) * (0.86 + 0.28 * cloudy(ground * 6.0, 4)) * (1.0 + 0.25 * h);
    // Bright lines away from a few young craters.
    vec2 young = ground - vec2(2.0, 3.55);
    float line = pow(noise(normalize(young) * 7.0 + 3.0), 3.0) * exp(-length(young) * 1.1);
    ground_light += line * 0.55;
    vec3 tint = mix(vec3(1.0), SUN, 0.75) * mix(vec3(1.0), vec3(0.90, 0.95, 1.05), seas);
    return tint * ground_light * (lit * 0.90 + 0.03);
}

// The sky

float thickness(vec2 q) {
#if DETAIL == 2
    return cloudy(q + 0.55 * cloudy(q * 1.3 + time * 0.006, 3), 7);
#else
    return cloudy(q + 0.55 * cloudy(q * 1.3 + time * 0.006, 2), 5);
#endif
}

// `details` is 0 for what shines back from water.
vec3 sky(vec2 p, float aspect, int details) {
    float up = clamp((p.y - HORIZON) / (1.0 - HORIZON), 0.0, 1.0);
    vec3 c = mix(LOW, HIGH, pow(up, 0.62));
    vec2 to_sun = p - vec2(SUN_PLACE.x * aspect, SUN_PLACE.y);
    float away = length(to_sun);
    float is_moon = smoothstep(0.0, 0.5, MOON);
    c += SUN * GLOW * (0.50 * exp(-away * 5.0) + 0.30 * exp(-away * 1.7)) * mix(1.0, 0.62, is_moon);
    if (RAYS > 0.0 && details > 0) {
        // By the direction and not by the angle, which jumps on one side.
        vec2 way = to_sun / max(away, 0.0001);
        float ray = noise(way * 4.0 + 20.0 + time * 0.03) * noise(way * 9.0 + 60.0 - time * 0.04);
        c += SUN * RAYS * (1.0 - is_moon) * ray * smoothstep(0.05, 0.3, away) * exp(-away * 1.5);
    }
    if (STARS > 0.0) {
        // Northern lights: curtains that hang from a few folded lines.
        float lights = is_moon * RAYS;
        if (lights > 0.0) {
            for (int i = 0; i < 3; i++) {
                float k = float(i);
                float x = p.x * (1.1 + 0.25 * k) + k * 4.7;
                float fold = 0.52 + 0.10 * k + 0.20 * (noise(vec2(x * 1.3, time * 0.035 + k)) - 0.5)
                    + 0.05 * noise(vec2(x * 4.0 - time * 0.05, k * 3.0));
                float above = p.y - fold;
                float curtain = smoothstep(-0.012, 0.03, above) * exp(-max(above, 0.0) * (5.5 + 2.0 * k));
                float threads = 0.35 + 0.65 * noise(vec2(x * 26.0 + 5.0 * noise(vec2(x * 3.0, time * 0.06)), time * 0.12));
                threads *= 0.55 + 0.45 * noise(vec2(x * 70.0, time * 0.2 + k));
                float strong = smoothstep(0.25, 0.7, noise(vec2(x * 0.9 + 9.0, time * 0.03 - k)));
                vec3 tint = mix(vec3(0.20, 1.0, 0.62), vec3(0.62, 0.35, 1.0), smoothstep(0.02, 0.28, above));
                c += lights * tint * curtain * threads * strong * 0.95;
            }
        }
        if (details > 0) {
            // The milky way, and stars of three sizes.
            float band = p.y - 0.78 - 0.42 * (p.x - aspect * 0.42);
            float milk = exp(-band * band * 26.0) * cloudy(p * 5.0 + 3.0, 5);
            c += STARS * vec3(0.55, 0.62, 0.85) * milk * 0.24 * smoothstep(0.1, 0.6, up);
            for (int i = 0; i < 3; i++) {
                vec2 q = p * (52.0 + 48.0 * float(i)) + float(i) * 17.0;
                vec2 cell = floor(q);
                float is_star = step(0.93 - 0.05 * milk, hash(cell));
                vec2 place = hash2(cell + 3.1) * 0.7 + 0.15;
                float wide = mix(0.16, 0.10, float(i) * 0.5) * (0.5 + 0.7 * hash(cell + 1.3));
                float shine = pow(smoothstep(wide, 0.0, length(fract(q) - place)), 1.6);
                float twinkle = 0.65 + 0.35 * sin(time * 1.3 + hash(cell + 5.0) * 40.0);
                vec3 tint = mix(vec3(1.0, 0.86, 0.72), vec3(0.75, 0.86, 1.0), hash(cell + 8.0));
                c += STARS * tint * is_star * shine * twinkle * smoothstep(0.02, 0.4, up) * 1.5
                    * smoothstep(SUN_SIZE, SUN_SIZE * 1.3, away);
            }
        }
    }
    float pixel = 1.2 / size.y;
    float disc = smoothstep(SUN_SIZE + pixel, SUN_SIZE - pixel, away) * step(0.001, SUN_SIZE);
    if (is_moon < 1.0) {
        vec3 sun = max(c, mix(SUN, vec3(1.0), 0.45)) + 0.06;
        // Haze in front of a low sun.
        sun = mix(sun, c * 1.12, 0.30 * smoothstep(0.35, -0.9, to_sun.y / max(SUN_SIZE, 0.001)) * step(SUN_PLACE.y, 0.6));
        // Too bright to have an edge.
        float blaze = smoothstep(SUN_SIZE * 1.22, SUN_SIZE * 0.55, away) * step(0.001, SUN_SIZE);
        c = mix(c, sun, blaze * (1.0 - is_moon));
    }
    if (is_moon > 0.0 && away < SUN_SIZE * 9.0) {
        float crescent = clamp(MOON * 2.0 - 1.0, 0.0, 1.0);
        float r = away / SUN_SIZE;
        vec3 light = normalize(mix(vec3(-0.16, 0.14, 0.97), vec3(-0.93, -0.22, 0.05), crescent));
        // Seen through a lot of air: nothing on it is sharp, least of all its edge.
        float edge = smoothstep(1.04, 0.95, r);
        vec3 face = SUN * 0.72;
        if (details > 0 && edge > 0.0) {
            vec2 q = to_sun / SUN_SIZE;
            q *= min(1.0, 0.985 / max(r, 0.001));
            // The air trembles a little.
            q += 0.010 * (vec2(noise(q * 5.0 + time * 0.5), noise(q * 5.0 + 9.0 - time * 0.45)) - 0.5);
            const float BLUR = 0.022;
            face = (moon(q, light) * 2.0 + moon(q + vec2(BLUR, BLUR * 0.4), light) + moon(q - vec2(BLUR, BLUR * 0.4), light)
                + moon(q + vec2(-BLUR * 0.4, BLUR), light) + moon(q - vec2(-BLUR * 0.4, BLUR), light)) / 6.0 * 1.42;
            // The air in front of it has the colour of the sky around it, and shines with it.
            vec3 air = c * 0.55 + SUN * 0.58;
            face = mix(face, air, 0.20 + 0.22 * smoothstep(0.55, 1.0, r));
        }
        vec3 behind = c * mix(1.0, 0.95, crescent);
        c = mix(c, mix(face, behind + face * 0.9, crescent), edge * is_moon);
        // Its light spills over the edge, and far into the haze around it.
        float bright = mix(1.0, 0.45, crescent);
        float spill = 0.34 * exp(-max(r - 0.90, 0.0) * 4.0) * smoothstep(0.55, 1.0, r) + 0.24 * exp(-max(r - 1.0, 0.0) * 0.85) * smoothstep(0.80, 1.05, r);
        float haze = 0.75 + 0.5 * cloudy(p * 7.0 + vec2(time * 0.02, 0.0), 4);
        float ring = exp(-pow((r - 3.6) * 1.9, 2.0));
        c += is_moon * bright * SUN * (spill * haze + 0.022 * ring);
    }
    if (COVER > 0.0) {
        // Flatter and smaller towards the horizon, as they are farther away there.
        float far = 1.0 / (up * 1.05 + 0.20);
        vec2 q = vec2((p.x - aspect * 0.5) * far * 1.15, far * 2.1) + vec2(time * 0.012 + 3.0, 0.0);
        float thick = details > 0 ? thickness(q) : cloudy(q + 0.3, 3) * 1.08;
        float edge = mix(0.70, 0.33, COVER);
        float here = smoothstep(edge, edge + 0.20, thick) * smoothstep(0.0, 0.10, up);
        if (here > 0.002) {
            // How much cloud is on the way to the light.
            vec2 way = vec2(-to_sun.x, to_sun.y * 1.4) * vec2(1.0, 1.0);
            way = normalize(way + 0.0001) * 0.085;
            float shade = 0.0;
#if DETAIL == 2
            for (int i = 1; i <= 4; i++) shade += max(cloudy(q + way * float(i) + 0.3, 4) * 1.04 - edge, 0.0);
            shade *= 0.25;
#else
            shade = max(cloudy(q + way * 2.0 + 0.3, 3) * 1.06 - edge, 0.0);
#endif
            float lit = exp(-shade * 7.5);
            float body = smoothstep(edge, edge + 0.42, thick);
            vec3 dark = mix(HIGH, CLOUD, 0.38) * mix(0.95, 0.66, body);
            vec3 cloud = mix(dark, CLOUD * 1.04, lit * mix(1.0, 0.72, body));
            // Light that shines through thin edges close to the sun.
            float through = (1.0 - body) * exp(-away * 3.2);
            cloud += SUN * GLOW * (0.95 * through + 0.20 * lit * exp(-away * 1.6));
            c = mix(c, cloud, here * mix(0.72, 0.97, body));
        }
    }
    if (is_moon > 0.0 && details > 0 && away < SUN_SIZE * 6.0) {
        // Thin cloud drifts across the moon, lit from behind.
        float near = exp(-pow(away / SUN_SIZE * 0.42, 2.0));
        vec2 q = vec2(p.x * 2.6 - time * 0.016, p.y * 9.5 + 0.9 * p.x);
        float veil = smoothstep(0.50, 0.68, cloudy(q + 0.5 * cloudy(q * 1.6 + 4.0, 3), 6) - 0.13 * to_sun.y / SUN_SIZE - 0.03);
        vec3 glowing = mix(CLOUD * 0.55, mix(CLOUD, SUN, 0.5) * 0.82, near);
        c = mix(c, glowing, veil * near * is_moon * 0.62);
    }
    return c;
}

// The land far away

float ridge(vec2 p) {
    float n = 1.0 - abs(2.0 * noise(p) - 1.0);
    return n * n;
}

// How high it is, where the eyes are at `EYES`.
float height(vec2 p, int steps) {
    vec2 q = p * 0.046 + 3.1;
    float sum = 0.0, part = 0.58, weight = 1.0;
    for (int i = 0; i < steps; i++) {
        float soft = noise(q);
        float n = mix(soft * 0.9, ridge(q), ROUGH);
        // Valleys are smooth, and tops are torn.
        sum += n * part * mix(1.0, weight, ROUGH);
        weight = clamp(n * 1.6, 0.0, 1.0);
        q = TURN * q + 5.1;
        part *= mix(0.34, 0.455, ROUGH);
    }
    if (STEPPED > 0.0) {
        float k = sum * 4.5, whole = floor(k), rest = k - whole;
        sum = mix(sum, (whole + smoothstep(0.55, 0.95, rest)) / 4.5 + 0.02 * rest, STEPPED);
    }
    // Lower where the sun is, and nothing close by.
    float way = (p.x / max(p.y, 1.0) - (SUN_PLACE.x - 0.5) * 1.6 * WIDE);
    float open = 1.0 - 0.45 * exp(-way * way * 5.0);
    return PEAKS * 52.0 * max(sum - 0.20, 0.0) * open * smoothstep(12.0, 46.0, p.y) - 0.05;
}

vec3 sun_way(float aspect) {
    return normalize(vec3((SUN_PLACE.x - 0.5) * aspect * WIDE, max(SUN_PLACE.y - HORIZON, 0.05) * WIDE, 1.0));
}

vec3 day_light() {
    return mix(SUN, vec3(1.0), 0.25) * mix(1.0, 0.34, clamp(STARS, 0.0, 1.0));
}

#ifdef LAND
// Mountains and hills, by going along the ray until it meets them. The last number is whether it did.
vec4 mountains(vec2 p, float aspect) {
    if (PEAKS <= 0.01 || p.y > HORIZON + 0.06 + PEAKS * 1.1) return vec4(0.0);
    vec3 ray = vec3((p.x - aspect * 0.5) * WIDE, (p.y - HORIZON) * WIDE, 1.0);
    const int STEPS = 420, FINE = 10;
    float z = 12.0, last = 12.0;
    bool is_hit = false;
    for (int i = 0; i < STEPS; i++) {
        vec3 at = ray * z + vec3(0.0, EYES, 0.0);
        float above = at.y - height(at.xz, 4);
        if (above < 0.0) { is_hit = true; break; }
        last = z;
        z += clamp(above * 0.25, z * 0.0022, z * 0.03);
        if (z > 120.0) break;
    }
    // Along a ridge the steps run out just above the ground.
    is_hit = is_hit || z < 119.0 && ray.y * z + EYES - height(ray.xz * z, 4) < 0.02 * z;
    if (!is_hit) return vec4(0.0);
    for (int i = 0; i < 6; i++) {
        float middle = (z + last) * 0.5;
        vec3 at = ray * middle + vec3(0.0, EYES, 0.0);
        if (at.y < height(at.xz, 4)) z = middle; else last = middle;
    }
    vec3 at = ray * z + vec3(0.0, EYES, 0.0);
    float e = 0.0016 * z;
    float h = height(at.xz, FINE);
    vec3 n = normalize(vec3(h - height(at.xz + vec2(e, 0.0), FINE), e, h - height(at.xz + vec2(0.0, e), FINE)));
    // The sun is behind them, so they are lit from the side a bit more than they would be.
    vec3 way = normalize(sun_way(aspect) * vec3(1.6, 1.0, 0.25) + vec3(0.0, 0.25, -0.35));
    float lit = clamp(dot(n, way), 0.0, 1.0);
    {
        // Shadows of what is in the way of the light.
        float free = 1.0;
        for (int i = 1; i <= 5; i++) {
            vec3 on = at + way * float(i * i) * 0.40;
            free = min(free, 1.0 + (on.y - height(on.xz, 3)) * 1.1 / float(i));
        }
        lit *= clamp(free, 0.0, 1.0) * 0.85 + 0.15;
    }
    float top = h / (PEAKS * 24.0 + 0.1);
    float grain = cloudy(at.xz * 1.1, 5);
    vec3 rock = mix(HILLS * 0.95, mix(HILLS, SAND, 0.55), grain);
    // Layers of stone.
    rock *= mix(1.0, 0.72 + 0.5 * noise(vec2(h * 7.0, grain * 2.0)), max(STEPPED, 0.35 * ROUGH));
    rock = mix(rock, SAND * 0.95, STEPPED * 0.65);
    vec3 green = mix(HILLS * 0.55, MEADOW * vec3(0.30, 0.42, 0.16) + (1.0 - MEADOW) * HILLS * 0.7, 0.6);
    float woods = smoothstep(0.60, 0.30, top + 0.35 * (grain - 0.5)) * smoothstep(0.35, 0.75, n.y) * max(TREES, MEADOW * 0.7);
    rock = mix(rock, green * (0.55 + 0.9 * noise(at.xz * 6.0)), woods);
    // Snow stays where it is flat and high.
    float line = mix(1.15, -0.25, SNOW);
    float snow = smoothstep(line, line + 0.16, top + 0.22 * (grain - 0.5)) * smoothstep(0.34, 0.62, n.y) * smoothstep(0.02, 0.12, SNOW);
    vec3 albedo = mix(rock, vec3(0.93, 0.95, 1.0), snow * mix(1.0, 0.6, woods));
    vec3 from_sky = mix(HIGH, LOW, 0.45) * (0.50 + 0.35 * n.y) + 0.03;
    vec3 c = albedo * (day_light() * lit * 1.25 + from_sky * 0.85);
    // The air between.
    float air = 1.0 - exp(-max(z - 8.0, 0.0) * mix(0.009, 0.026, MIST));
    vec3 near_sun = LOW + SUN * GLOW * 0.30 * exp(-length(p - vec2(SUN_PLACE.x * aspect, SUN_PLACE.y)) * 2.6);
    return vec4(mix(c, near_sun, clamp(air, 0.0, 0.93)), 1.0);
}

#endif

// Low hills where there are no mountains.
vec3 hills(vec3 c, vec2 p, float aspect) {
    float x = p.x - aspect * 0.5;
    float flat_land = smoothstep(0.35, 0.05, PEAKS);
    if (flat_land <= 0.0 || p.y > HORIZON + 0.16) return c;
    float rough = 0.010 * cloudy(vec2(x * 14.0, 3.0), 5);
    float back = HORIZON + 0.030 * noise(vec2(x * 2.2 + 31.0, 0.0)) + 0.045 * noise(vec2(x * 1.1 + 7.0, 2.0))
        - 0.033 + 0.03 * smoothstep(0.25, 0.9, -x) + rough * 0.6;
    float front = HORIZON + 0.05 * noise(vec2(x * 3.1 + 2.0, 9.0)) - 0.040 + 0.05 * smoothstep(0.35, 1.0, x) + rough;
    float soft = 1.0 / size.y;
    float folds = cloudy(vec2(p.x * 30.0, p.y * 60.0), 4) - 0.47;
    vec3 tint = mix(HILLS, vec3(0.86, 0.90, 0.97) * (LOW + 0.1), SNOW * 0.65);
    c = mix(c, mix(tint, LOW, 0.66) * (1.0 + 0.10 * folds), smoothstep(soft, -soft, p.y - back) * flat_land);
    c = mix(c, mix(tint, LOW, 0.28) * (1.0 + 0.45 * folds), smoothstep(soft, -soft, p.y - front) * flat_land);
    return c;
}

// A town at the water, whose windows light up at night.
vec3 city(vec3 c, vec2 p, float aspect) {
    if (CITY <= 0.0 || p.y > HORIZON + 0.40) return c;
    float night = clamp(STARS + MIST * 0.3 + 0.25, 0.0, 1.0);
    for (int i = 0; i < 4; i++) {
        float k = float(3 - i);
        float many = 17.0 + k * 9.0;
        float id = floor(p.x * many + k * 7.3);
        float across = fract(p.x * many + k * 7.3);
        float middle = exp(-pow((p.x / aspect - 0.42 - 0.10 * k) * 2.3, 2.0));
        float tall = CITY * (0.035 + (0.24 - 0.030 * k) * pow(hash(vec2(id, k + 4.0)), 2.0) * middle + 0.07 * hash(vec2(id, k)) * middle + 0.025 * k * middle);
        float wide = 0.34 + 0.16 * hash(vec2(id, k + 9.0));
        float up = p.y - HORIZON;
        // Some get narrower towards the top, and a few have a mast.
        float kind = hash(vec2(id, k + 12.0));
        if (kind > 0.55) wide *= up > tall * 0.72 ? 0.62 : 1.0;
        float here = step(up, tall) * step(abs(across - 0.5), wide);
        if (kind > 0.82) here = max(here, step(abs(across - 0.5), 0.022) * step(up, tall * 1.22));
        if (here < 0.5) continue;
        float side = smoothstep(-0.5, 0.5, (across - 0.5) * sign(SUN_PLACE.x * aspect - p.x));
        vec3 wall = mix(HILLS * 0.55, LOW, 0.16 + 0.17 * k) * (0.80 + 0.35 * side * (1.0 - night));
        wall = mix(wall, LOW + SUN * GLOW * 0.25, 0.15 * exp(-up * 14.0) + 0.10 * k * MIST);
        // Windows, by floors.
        vec2 w = vec2(across * (5.0 + floor(5.0 * hash(vec2(id, 2.0)))), up * (190.0 + 30.0 * k));
        vec2 cell = floor(w), f = fract(w);
        float pane = step(0.22, f.x) * step(f.x, 0.80) * step(0.25, f.y) * step(f.y, 0.78);
        float busy = hash(cell + vec2(id * 7.0, k * 3.0));
        float is_lit = step(1.0 - 0.52 * night, busy);
        vec3 lamp = mix(vec3(1.0, 0.74, 0.40), vec3(0.80, 0.90, 1.0), step(0.78, hash(cell + id)));
        float fades = smoothstep(0.0, 0.5, size.y / 900.0);
        wall += lamp * pane * is_lit * night * (0.35 + 0.65 * hash(cell + 5.0)) * 0.85 * fades * (1.0 - 0.18 * k);
        // By day they show the sky.
        wall = mix(wall, mix(LOW, HIGH, 0.5), pane * (1.0 - night) * 0.35);
        c = wall;
        if (kind > 0.82 && up > tall) c = mix(HILLS, vec3(1.0, 0.15, 0.10), step(tall * 1.19, up) * (0.5 + 0.5 * sin(time * 2.0 + id)));
    }
    // What shines over a town at night.
    float over = exp(-max(p.y - HORIZON, 0.0) * 7.0) * exp(-pow((p.x / aspect - 0.5) * 2.0, 2.0));
    return c + vec3(1.0, 0.62, 0.32) * over * CITY * clamp(STARS, 0.0, 1.0) * 0.16;
}

// Rows of trees, the farther ones in the haze. `q` is over a tree: x from its middle, y from its foot,
// both in heights of it. Returns how much of it is here, its light and the snow on it.
vec3 pine(vec2 q, float id) {
    if (q.y < 0.0 || q.y > 1.02) return vec3(0.0);
    float side = q.x < 0.0 ? 3.0 : 8.0, out_ = abs(q.x);
    // Branches hang down and are of many lengths, and light comes through between them.
    float boughs = 17.0 + 8.0 * hash(vec2(id, 1.0));
    float k = (q.y + out_ * 0.30) * boughs + 2.2 * noise(vec2(q.y * 11.0, id + side));
    float one = floor(k), rest = fract(k);
    float longest = 0.205 * pow(max(1.0 - q.y, 0.0), 0.92) + 0.006;
    float wide = longest * (0.50 + 0.72 * hash(vec2(one, id + side)));
    float needles = noise(vec2(q.x * 150.0 + id, q.y * 95.0)) * 0.6 + noise(vec2(q.x * 60.0, q.y * 130.0 + id)) * 0.4;
    float here = smoothstep(0.006, -0.010, out_ - wide * (0.80 + 0.45 * needles));
    here *= smoothstep(0.02, 0.30, 1.0 - rest + 0.55 * needles - 0.55 * out_ / wide + 0.25 * (1.0 - out_ / longest));
    here = max(here, smoothstep(0.52, 0.30, out_ / longest) * step(0.20, needles));
    here *= smoothstep(0.05, 0.10, q.y + 0.04 * hash(vec2(id, 7.0)));
    float trunk = step(out_, 0.011 * (1.2 - q.y)) * step(q.y, 0.95);
    float light = (0.25 + 0.75 * needles) * (0.45 + 0.55 * rest) * (0.55 + 0.45 * out_ / longest);
    float snow = smoothstep(0.52, 0.86, rest + 0.5 * (needles - 0.5)) * here;
    return vec3(max(here, trunk), mix(light, 0.12, trunk * (1.0 - here)), snow);
}

vec3 leafy(vec2 q, float id) {
    if (q.y < 0.0 || q.y > 1.1) return vec3(0.0);
    vec2 r = (q - vec2(0.0, 0.64)) * vec2(1.0, 1.08);
    float edge = 0.36 + 0.16 * (cloudy(q * 5.0 + id * 3.0, 4) - 0.47) + 0.07 * (noise(q * 26.0 + id) - 0.5);
    float here = smoothstep(0.010, -0.010, length(r) - edge);
    float crown = here;
    here = max(here, smoothstep(0.004, -0.004, abs(q.x + 0.02 * sin(q.y * 9.0 + id)) - 0.026 * (1.3 - q.y)) * step(q.y, 0.6));
    float light = crown * (0.38 + 0.9 * cloudy(q * 11.0 + id, 4) * (0.45 + q.y * 0.65)) + (1.0 - crown) * 0.18;
    return vec3(here, light, crown * smoothstep(0.62, 0.8, q.y + 0.4 * noise(q * 20.0) - 0.2));
}

vec3 trees(vec3 c, vec2 p, float aspect, int details) {
    if (TREES <= 0.0) return c;
#if DETAIL == 2
    const int ROWS = 5;
#else
    const int ROWS = 3;
#endif
    for (int i = 0; i < ROWS; i++) {
        // 1 is the row that is closest.
        float near = float(i + 1) / float(ROWS);
        if (details == 0 && near > 0.7) break;
        // Those close by would stand in the water.
        if (near > 0.5 && DRY < 0.6) break;
        float foot = HORIZON - 0.002 - 0.13 * near * near * near;
        float tall = mix(0.045, 0.40, pow(near, 1.9));
        if (p.y < foot - 0.03 || p.y > foot + tall * 1.35) continue;
        float apart = tall * mix(0.30, 0.52, LEAVES) * mix(1.0, 0.85, near);
        float cell = floor(p.x / apart);
        for (int j = -2; j <= 2; j++) {
            float id = cell + float(j) + float(i) * 57.0;
            float where = (cell + float(j) + 0.15 + 0.7 * hash(vec2(id, 3.0))) * apart;
            // Open in the middle, where the words and the sun are.
            float side = abs(where / aspect - 0.5) * 2.0;
            float wanted = mix(0.95, smoothstep(mix(0.45, 0.72, near), 1.0, side) * 1.3, smoothstep(0.35, 0.7, near));
            if (hash(vec2(id, 8.0)) > TREES * wanted) continue;
            float own = tall * (0.62 + 0.55 * hash(vec2(id, 5.0)));
            float base = foot + 0.012 * near * (hash(vec2(id, 6.0)) - 0.5);
            vec2 q = (p - vec2(where, base)) / own;
            q.x += 0.012 * q.y * q.y * sin(time * 0.7 + id) * (0.4 + SWELL);
            if (abs(q.x) > 0.55) continue;
            vec3 tree = LEAVES > 0.5 ? leafy(q, id) : pine(q, id);
            if (tree.x <= 0.0) continue;
            vec3 dark = mix(vec3(0.055, 0.105, 0.085), HILLS * 0.45, 0.45);
            vec3 green = LEAVES > 0.5 ? mix(vec3(0.24, 0.36, 0.12), SAND * 0.9, 0.35 + 0.4 * FLOWERS * hash(vec2(id, 9.0))) : vec3(0.15, 0.27, 0.19);
            float sunny = smoothstep(-0.4, 0.5, q.x * sign(SUN_PLACE.x * aspect - where) * 2.2);
            vec3 tint = mix(dark, green, tree.y) * (0.30 * mix(HIGH, LOW, 0.5) * 2.0 + day_light() * (0.25 + 0.85 * sunny * tree.y));
            tint = mix(tint, (mix(HIGH, LOW, 0.5) * 0.55 + day_light() * (0.25 + 0.45 * sunny)) * vec3(0.95, 0.97, 1.0), tree.z * smoothstep(0.15, 0.7, SNOW) * 0.9);
            // Light around the edge when the sun is behind.
            tint += SUN * GLOW * 0.20 * exp(-abs(where - SUN_PLACE.x * aspect) * 3.0) * tree.y;
            tint = mix(tint, mix(LOW, CLOUD, 0.2), (1.0 - near) * mix(0.42, 0.86, MIST));
            c = mix(c, tint, tree.x);
        }
    }
    return c;
}

// Everything between the sky and the ground.
#ifndef LAND
vec3 far_away(vec3 c, vec2 p, float aspect) {
    vec4 rocks = texture(land, vec2(p.x / aspect, min((p.y - HORIZON) / (1.0 - HORIZON), 0.999)));
    rocks *= step(0.01, PEAKS);
    c = hills(c, p, aspect);
    c = c * (1.0 - rocks.a) + rocks.rgb;
    return city(c, p, aspect);
}

vec3 streak(vec3 c, vec2 p, float aspect, vec4 ends, vec4 shape, vec4 tint) {
    if (tint.a <= 0.0) return c;
    vec2 from = vec2(ends.x * aspect, ends.y), way = vec2(ends.z * aspect, ends.w) - from;
    float whole = max(length(way), 0.0001);
    way /= whole;
    vec2 q = p - from;
    float along = dot(q, way) / whole, across = dot(q, vec2(-way.y, way.x));
    // What is torn drifts in the wind, more the longer it has been there.
    float old = clamp(along, 0.0, 1.0);
    vec2 n = vec2(across * 9.0, along * whole * 9.0);
    across += shape.z * old * 0.10 * (cloudy(n * 0.5 + vec2(time * 0.05, 3.0), 4) - 0.47);
    float wide = mix(shape.x, shape.y, pow(old, 0.8)) + 0.0006;
    float body = cloudy(vec2(across * 22.0, along * whole * 22.0 + time * 0.25), 5);
    float r = abs(across) / wide + shape.z * (body - 0.47) * 2.4;
    float ends_soft = smoothstep(-0.01, 0.01, along) * smoothstep(1.02, mix(0.45, 0.85, shape.w), along);
    float inside = smoothstep(1.0, 0.15, r) * ends_soft;
    float hot = exp(-old * mix(1.5, 26.0, shape.w));
    vec3 smoke = mix(mix(HIGH, LOW, 0.5) * 0.7, CLOUD, smoothstep(0.25, 0.75, body + 0.3 * across / wide * sign(SUN_PLACE.x - ends.x))) + tint.rgb * hot * tint.a * 0.8;
    c = mix(c, smoke, inside * shape.w * mix(0.95, 0.45, old));
    // Light, and its shine in the air around it.
    float core = exp(-pow(abs(across) / (wide * 0.55), 2.0)) * ends_soft * hot;
    c += tint.rgb * tint.a * (core * mix(1.0, 1.4, shape.w) + vec3(0.6) * smoothstep(0.5, 1.2, tint.a) * pow(core, 3.0));
    float near = length(q - way * clamp(dot(q, way), 0.0, whole * mix(1.0, 0.08, shape.w)));
    return c + tint.rgb * tint.a * (0.16 * exp(-near * 9.0) + 0.05 * exp(-near * 2.6));
}

// The sea

const mat2 DRIFT = mat2(0.80, 0.60, -0.60, 0.80);

// How high the water is. Its crests are sharper than its valleys.
float water(vec2 p, int steps) {
    float sum = 0.0, part = 0.50, pace = 0.55;
    for (int i = 0; i < steps; i++) {
        float wave = 1.0 - abs(2.0 * noise(p * vec2(0.75, 1.15) + vec2(0.13, time * pace)) - 1.0);
        sum += part * wave * wave;
        p = DRIFT * p * 1.93 + 2.7;
        part *= 0.46;
        pace *= 1.35;
    }
    return sum;
}

// Where the sand ends, for a place along the shore.
float shoreline(float x) {
    float away = DRY * DRY * 14.0 + smoothstep(0.80, 1.0, DRY) * 900.0;
    return 1.92 + away - 0.24 * sin(TIDE) + 0.16 * sin(x * 0.9 + 1.0)
        + 0.20 * (noise(vec2(x * 1.7, time * 0.10)) - 0.5) + 0.05 * noise(vec2(x * 7.0, time * 0.2));
}

vec3 mirror(vec3 ray, float aspect) {
    ray.z = max(ray.z, 0.05);
    vec2 p = vec2(aspect * 0.5 + ray.x / ray.z / WIDE, HORIZON + abs(ray.y) / ray.z / WIDE);
    vec2 q = vec2(p.x, min(p.y, 1.25));
    vec3 c = sky(q, aspect, 0);
#if DETAIL == 2
    c = far_away(c, q, aspect);
#endif
    return c;
}

float dunes(vec2 p) {
    float wind = sin(p.y * 46.0 + 5.0 * noise(p * vec2(1.6, 3.0)) + p.x * 4.0);
    return 0.55 * cloudy(p * vec2(1.3, 2.6), 4) + 0.030 * wind * noise(p * 1.1 + 5.0) + 0.05 * noise(p * 23.0);
}

// Blades of grass at the sides, close by. Returns how much of one is here and how light it is.
vec2 grass(vec2 p, float aspect) {
    vec2 found = vec2(0.0);
    for (int side = 0; side < 2; side++) {
        float x = side == 0 ? p.x : aspect - p.x;
        if (x > 0.44 || p.y > 0.44) continue;
#if DETAIL == 2
        const int LAYERS = 4;
#else
        const int LAYERS = 2;
#endif
        for (int i = 0; i < LAYERS; i++) {
            float k = float(i) + float(side) * 10.0;
            float many = 46.0 + 9.0 * float(i);
            for (int j = -4; j <= 9; j++) {
                float id = floor(x * many) - float(j);
                float base = (id + hash(vec2(id, k))) / many;
                if (base < -0.10 || base > 0.34) continue;
                float tall = (0.36 - 0.9 * max(base, 0.0)) * (0.45 + 0.75 * hash(vec2(id, k + 2.0)));
                float h = p.y / max(tall, 0.01);
                if (h > 1.0 || tall < 0.02) continue;
                float gust = noise(vec2(base * 3.0 - time * 0.45, k)) - 0.35;
                float bend = (0.05 + 0.15 * hash(vec2(id, k + 4.0)) + 0.07 * gust * (0.5 + SWELL)) * tall * 3.0;
                float off = abs(x - base - bend * h * h);
                float wide = 0.0042 * (1.0 - h * 0.92) * (0.6 + 0.7 * hash(vec2(id, k + 6.0)));
                float here = smoothstep(wide + 1.0 / size.y, wide, off);
                float light = 0.28 + 0.72 * h * (0.55 + 0.45 * hash(vec2(id, k + 8.0))) + 0.10 * float(i);
                found = mix(found, vec2(1.0, light), here);
            }
        }
    }
    return found;
}

vec3 ground(vec2 pixel, vec2 p, float aspect) {
    vec3 ray = normalize(vec3((p.x - aspect * 0.5) * WIDE, (p.y - HORIZON) * WIDE, 1.0));
    float depth = EYES / WIDE / max(HORIZON - p.y, 0.0008);
    vec2 at = vec2((p.x - aspect * 0.5) * depth * WIDE, depth);
    vec3 to_sun = normalize(vec3((SUN_PLACE.x - 0.5) * aspect * WIDE, max(SUN_PLACE.y - HORIZON, 0.03) * WIDE, 1.0));
    // The sea comes up the sand and goes back.
    float edge = shoreline(at.x);
    float out_there = depth - edge;
    float night = clamp(STARS, 0.0, 1.0);

    // Sand: dry in front, wet and shining where the water was.
    vec3 sand = vec3(0.0);
    if (out_there < 0.6) {
        float e = 0.004;
        float h = dunes(at);
        vec2 slope = vec2(dunes(at + vec2(e, 0.0)) - h, dunes(at + vec2(0.0, e)) - h) / e;
        float highest = edge + 0.24 * sin(TIDE) - 0.24;
        float wet = smoothstep(-0.30, 0.02, depth - highest + 0.16 * (noise(at * 3.0) - 0.5));
        vec3 n = normalize(vec3(-slope.x * 0.22, 1.0, -slope.y * 0.22) * vec3(1.0 - wet * 0.9, 1.0, 1.0 - wet * 0.9));
        float lit = max(dot(n, normalize(to_sun + vec3(0.0, 0.55, 0.0))), 0.0);
        float grain = hash(floor(pixel)) - 0.5;
        float coarse = noise(at * 160.0) - 0.5;
        sand = SAND * (0.52 + 0.56 * lit + 0.10 * (h - 0.5)) * (1.0 + 0.10 * grain + 0.10 * coarse);
        float far = smoothstep(30.0, 3.0, depth);
        if (MEADOW > 0.0) {
            // Grass in tufts, with the wind going over it.
            float tufts = cloudy(at * vec2(9.0, 5.0), 5);
            float blades = noise(at * vec2(95.0, 16.0)) * 0.6 + noise(at * vec2(210.0, 30.0) + 7.0) * 0.4;
            float wind = noise(at * vec2(0.7, 0.5) + vec2(time * 0.35, 0.0));
            vec3 green = mix(vec3(0.13, 0.20, 0.07), vec3(0.42, 0.50, 0.18), 0.55 * tufts + 0.45 * blades * far + 0.12 * wind);
            green = mix(green, green * SAND * 1.7, 0.45);
            vec3 lawn = green * (mix(HIGH, LOW, 0.6) * 0.55 + day_light() * (0.55 + 0.45 * lit));
            lawn += SUN * GLOW * 0.10 * blades * far;
            if (FLOWERS > 0.0) {
                for (int i = 0; i < 3; i++) {
                    vec2 f = at * (9.0 + 7.0 * float(i)) + float(i) * 31.0;
                    vec2 one = floor(f);
                    float there = step(1.0 - 0.55 * FLOWERS * smoothstep(0.35, 0.65, noise(one * 0.13 + float(i) * 5.0)), hash(one + 9.0));
                    vec2 d = fract(f) - 0.25 - 0.5 * hash2(one);
                    float turn = atan(d.y, d.x) * 5.0;
                    float bloom = smoothstep(0.20, 0.13, length(d * vec2(1.0, 1.9)) * (1.0 + 0.16 * cos(turn)));
                    float which = hash(one + 4.0);
                    vec3 tint = which < 0.34 ? mix(SUN, vec3(1.0, 0.82, 0.25), 0.5) : which < 0.67 ? vec3(0.86, 0.30, 0.38) : mix(vec3(0.66, 0.52, 0.95), CLOUD, 0.25);
                    lawn = mix(lawn, tint * (mix(HIGH, LOW, 0.7) * 0.5 + day_light() * 0.75), there * bloom * 0.92);
                }
            }
            sand = mix(sand, lawn, MEADOW);
        }
        if (SNOW > 0.0) {
            float drifts = cloudy(at * vec2(0.45, 0.55) + 3.0, 5);
            float d2 = cloudy(at * vec2(0.45, 0.55) + 3.0 + vec2(0.05, 0.03), 5);
            float side = clamp(0.5 + (drifts - d2) * 7.0 * sign(SUN_PLACE.x - 0.5), 0.0, 1.0);
            vec3 white = vec3(0.93, 0.95, 1.0) * (mix(HIGH, LOW, 0.62) * 0.66 + day_light() * mix(0.14, 0.52, side));
            white *= 1.0 + 0.05 * grain;
            white += SUN * step(0.9955, hash(floor(at * 240.0))) * 0.5 * (0.5 + 0.5 * sin(time * 1.6 + at.x * 90.0)) * far;
            sand = mix(sand, white, smoothstep(0.25, 0.65, SNOW + 0.5 * (drifts - 0.5)));
        }
        // Grains that catch the light, and a few bits of shell.
        float bare = (1.0 - MEADOW) * smoothstep(0.5, 0.2, SNOW);
        sand += SUN * GLOW * step(0.9965, hash(floor(at * 210.0))) * 0.45 * (1.0 - wet) * bare;
        vec2 cell = floor(at * 7.0);
        float shell = smoothstep(0.075, 0.055, length((fract(at * 7.0) - 0.2 - 0.6 * hash2(cell)) * vec2(1.0, 1.7)));
        sand = mix(sand, mix(SAND, vec3(1.0), 0.6) * (0.55 + 0.5 * lit), shell * step(0.90, hash(cell + 2.0)) * 0.85 * bare * step(DRY, 0.5));
        vec3 film = reflect(ray, n);
        float facing = pow(1.0 - clamp(-dot(ray, n), 0.0, 1.0), 3.0);
        sand = mix(sand, LOW, smoothstep(14.0, 190.0, depth) * mix(0.45, 0.85, MIST));
        vec3 soaked = mix(SAND, vec3(0.34, 0.33, 0.30), max(MEADOW, SNOW) * 0.7) * mix(0.50, 0.42, night) * (0.92 + 0.14 * coarse);
        vec3 shine = mirror(film, aspect) + SUN * GLOW * 0.8 * pow(max(dot(film, to_sun), 0.0), 60.0);
        sand = mix(sand, mix(soaked, shine, 0.24 + 0.62 * facing), wet * 0.95);
    }

    vec3 sea = vec3(0.0);
    if (out_there > -0.02) {
#if DETAIL == 2
        const int STEPS = 7;
#else
        const int STEPS = 4;
#endif
        float e = 0.012 + depth * 0.010;
        vec2 q = at * 1.35;
        // A lake.
        float still = smoothstep(0.30, 0.10, SWELL);
        float h = water(q, STEPS);
        vec2 slope = vec2(water(q + vec2(e, 0.0), STEPS) - h, water(q + vec2(0.0, e), STEPS) - h) / e;
        // Waves that are smaller than a pixel only make it dimmer.
        slope *= (0.13 + 0.17 * SWELL) * mix(1.0, 0.16, still) * mix(1.0, 0.30, smoothstep(3.0, 40.0, depth)) * smoothstep(0.0, 1.4, out_there + 0.25);

        // Three waves that roll in, grow and break. `steep` is their side, `white` their foam.
        float steep = 0.0, white = 0.0, high = 0.0;
        for (int i = 0; i < 3; i++) {
            float turn = fract(TIDE / 6.2832 * 0.5 + float(i) / 3.0);
            float place = edge + mix(7.5, 0.10, pow(turn, 0.85))
                + 0.55 * (noise(vec2(at.x * 0.45 + float(i) * 9.0, turn * 1.5)) - 0.5);
            float wide = mix(0.60, 0.26, turn) * (0.70 + SWELL * 0.35);
            float off = (depth - place) / wide;
            float grown = smoothstep(0.0, 0.45, turn) * smoothstep(1.0, 0.90, turn) * (0.45 + 0.45 * SWELL) * (1.0 - 0.9 * still);
            float shape = exp(-off * off * (off < 0.0 ? 5.0 : 1.2));
            high += shape * grown;
            steep += grown * shape * (off < 0.0 ? -off * 5.0 : -off * 1.2);
            float torn = cloudy(vec2(at.x * 4.5 + float(i) * 5.0, depth * 5.0 - time * 0.5), 5);
            float breaking = smoothstep(0.40, 0.85, turn + 0.28 * (noise(vec2(at.x * 1.1, float(i) * 7.0 + turn)) - 0.5));
            white = max(white, grown * breaking * smoothstep(0.42, 0.66, torn + 0.42 * shape - 0.14)
                * smoothstep(-1.1, -0.35, off) * smoothstep(2.6, 0.2, off) * 1.35);
        }
        vec3 n = normalize(vec3(-slope.x, 1.0, -slope.y + steep * 0.75));
        float facing = clamp(-dot(ray, n), 0.0, 1.0);
        float glance = 0.03 + 0.97 * pow(1.0 - facing, 5.0);
        vec3 bent = reflect(ray, n);
        vec3 body = mix(SHALLOW, DEEP, smoothstep(0.1, 5.5, out_there - high * 1.4));
        float light = mix(0.70, 1.0, clamp(LOW.g, 0.0, 1.0));
        // Light that comes through the top of a wave.
        body = body * (0.62 + 0.42 * h) * light + SHALLOW * (high * 0.34 + max(h - 0.55, 0.0) * 0.5) * light;
        sea = mix(body, mirror(bent, aspect), clamp(glance, 0.0, 1.0) * 0.92);
        // The path of light below the sun: a wide shine, and sparks.
        float toward = max(dot(bent, to_sun), 0.0);
        sea += SUN * GLOW * (0.50 * pow(toward, 26.0) + 1.9 * pow(toward, 260.0)) * (1.0 - 0.6 * white);
        vec3 foam = mix(vec3(1.0), LOW, mix(0.22, 0.55, night)) * mix(1.0, 0.80, night) * (0.72 + 0.34 * noise(at * 30.0));
        sea = mix(sea, foam, clamp(white, 0.0, 0.96));
        sea = mix(sea, LOW, smoothstep(16.0, 190.0, depth) * 0.40);
    }
    // The last of the water is thin, and the sand shows through.
    float covered = smoothstep(0.0, 0.03, out_there) * mix(0.40, 1.0, smoothstep(0.0, 0.70, out_there));
    vec3 c = mix(sand, sea, covered);

    // Foam where the water ends, and the lace that it leaves behind.
    vec2 f = at * vec2(7.0, 11.0) + vec2(0.0, time * 0.10);
    vec2 cell = floor(f);
    float nearest = 9.0, second = 9.0;
    for (int y = -1; y <= 1; y++) for (int x = -1; x <= 1; x++) {
        vec2 other = cell + vec2(x, y);
        vec2 middle = other + 0.5 + 0.42 * sin(time * 0.35 + 6.28 * hash2(other));
        float d = length(f - middle + 0.35 * (noise(f * 2.3) - 0.5));
        if (d < nearest) { second = nearest; nearest = d; } else { second = min(second, d); }
    }
    float net = smoothstep(0.17, 0.03, second - nearest) * (0.6 + 0.4 * noise(f * 5.0));
    float rim = smoothstep(-0.010, 0.006, out_there) * smoothstep(0.085, 0.012, out_there + 0.04 * (noise(at * 22.0) - 0.5));
    float left = smoothstep(0.95, 0.05, out_there) * smoothstep(0.0, 0.03, out_there) * smoothstep(0.30, 0.62, noise(at * vec2(1.7, 3.1) + 4.0));
    vec3 pale = mix(vec3(1.0), LOW, mix(0.18, 0.50, night)) * mix(1.0, 0.85, night);
    // A lake has hardly any foam.
    float lake = 1.0 - 0.85 * smoothstep(0.15, 0.4, max(DRY, PEAKS));
    rim *= lake;
    left *= lake;
    c = mix(c, c * 0.72, smoothstep(0.035, 0.0, -out_there) * step(out_there, 0.0) * 0.6);
    c = mix(c, pale, clamp(rim * (0.70 + 0.3 * noise(at * 60.0)) + net * left * 0.85, 0.0, 0.95));
    return c;
}

#endif

#ifdef LAND
void main() {
    float aspect = size.x / size.y;
    vec4 sum = vec4(0.0);
    for (int i = 0; i < 4; i++) {
        vec2 pixel = gl_FragCoord.xy + vec2(float(i / 2), float(i % 2)) * 0.5 - 0.25;
        vec4 one = mountains(vec2(pixel.x, pixel.y + size.y * HORIZON) / size.y, aspect);
        sum += vec4(one.rgb * one.a, one.a) * 0.25;
    }
    color = sum;
}
#else
void main() {
    vec2 pixel = gl_FragCoord.xy;
    vec2 p = pixel / size.y;
    float aspect = size.x / size.y;
    vec3 c;
    if (p.y > HORIZON) {
        c = sky(p, aspect, 1);
        c = far_away(c, p, aspect);
    } else {
        c = ground(pixel, p, aspect);
    }
    c = trees(c, p, aspect, 1);
    for (int i = 0; i < 3; i++) c = streak(c, p, aspect, FROM(i), SHAPE(i), TINT(i));
    if (MIST > 0.0) {
        float band = exp(-abs(p.y - HORIZON) * 9.0);
        float drift = 0.35 + 0.75 * cloudy(vec2(p.x * 2.0 - time * 0.03, p.y * 7.0), 4);
        c = mix(c, mix(LOW, CLOUD, 0.35), MIST * band * drift * 0.85);
    }
#if DETAIL > 0
    vec2 blade = SNOW < 0.5 && STEPPED < 0.5 ? grass(p, aspect) : vec2(0.0);
    if (blade.x > 0.0) {
        vec3 tint = mix(HILLS * 0.42, mix(vec3(0.42, 0.50, 0.24), SAND, 0.45) * mix(1.0, 0.42, clamp(STARS, 0.0, 1.0)), blade.y);
        tint += SUN * GLOW * 0.16 * blade.y * blade.y;
        c = mix(c, tint, blade.x);
    }
#endif
    if (RAIN > 0.0) {
        for (int i = 0; i < 3; i++) {
            float far = 1.0 + float(i) * 0.9;
            vec2 q = vec2(p.x + p.y * 0.10, p.y) * vec2(95.0, 3.6) * far;
            float column = floor(q.x);
            q.y += time * (5.5 + 2.0 * hash(vec2(column, far))) + hash(vec2(column, 3.0 + far)) * 20.0;
            float drop = step(0.76, hash(vec2(column, floor(q.y) + far * 17.0)));
            float streak = smoothstep(0.32, 0.02, abs(fract(q.x) - 0.5)) * smoothstep(0.0, 0.7, fract(q.y))
                * smoothstep(1.0, 0.94, fract(q.y));
            c += drop * streak * RAIN * 0.10 / far;
        }
    }
    if (SNOWFALL > 0.0) {
#if DETAIL == 2
        const int FLAKES = 7;
#else
        const int FLAKES = 4;
#endif
        for (int i = 0; i < FLAKES; i++) {
            // From far to close: small and many, then a few that are out of focus.
            float k = float(i) / float(FLAKES - 1);
            float many = mix(95.0, 5.0, pow(k, 0.45));
            vec2 q = p * many;
            q.y += time * mix(1.6, 1.0, k) + 0.0;
            q.x += 0.9 * sin(time * 0.35 + q.y * 0.22 + k * 9.0) + time * 0.25 * (SWELL - 0.4) + k * 31.0;
            vec2 cell = floor(q);
            vec2 d = fract(q) - 0.25 - 0.5 * hash2(cell + k * 50.0);
            float wide = 0.03 + 0.13 * pow(hash(cell + 2.0 + k), 2.5);
            float blur = mix(0.05, 0.16, k);
            float flake = smoothstep(wide + blur, wide - blur * 0.6, length(d)) * step(1.0 - 0.42 * SNOWFALL, hash(cell + 7.0));
            c = mix(c, mix(vec3(0.95), LOW + 0.25, 0.25) * mix(1.0, 0.72, clamp(STARS, 0.0, 1.0)), flake * mix(0.62, 0.22, k));
        }
    }
    if (SPARKS > 0.0) {
        // Small lights that wander: fireflies, or embers.
        for (int i = 0; i < 3; i++) {
            float k = float(i);
            vec2 q = p * (9.0 + 5.0 * k) + vec2(0.3 * sin(time * 0.31 + k), -time * 0.06) + k * 13.0;
            vec2 cell = floor(q);
            vec2 d = fract(q) - 0.5 - 0.3 * sin(time * vec2(0.5, 0.63) * (0.6 + hash(cell)) + 6.28 * hash2(cell));
            float blink = pow(0.5 + 0.5 * sin(time * (0.8 + hash(cell + 1.0)) + 40.0 * hash(cell + 3.0)), 3.0);
            float there = step(1.0 - 0.42 * SPARKS, hash(cell + 6.0)) * smoothstep(0.72, 0.30, p.y);
            float r = length(d);
            c += mix(SUN, vec3(1.0, 0.80, 0.35), 0.6) * there * blink * (exp(-r * r * 900.0) * 1.3 + exp(-r * 14.0) * 0.22);
        }
    }
    vec2 middle = pixel / size - 0.5;
    c *= 1.0 - 0.36 * dot(middle, middle);
    // Without this, a calm sky shows steps.
    c += (hash(pixel + fract(time)) - 0.5) / 255.0 * 1.5;
    color = vec4(clamp(c, 0.0, 1.0), 1.0);
}
#endif
