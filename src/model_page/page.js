"use strict";

// Shows a model that the browser has checked and turned into triangles. Everything that a model
// says is put on the page as text only.

const $ = (id) => document.getElementById(id);
const canvas = $("picture");
const calm = matchMedia("(prefers-reduced-motion: reduce)");
const START = { yaw: -0.5, pitch: 0.42, zoom: 1 };
// It stops moving by itself after this long without a hand on it.
const RESTS_AFTER = 45000;
const FIELD = 0.6;

const view = { ...START };
let apart = 0;
let apartGoal = 0;
let model = null;
let gl = null;
let program = null;
let shadow = null;
let chosen = -1;
let under = -1;
let isTurningAlone = !calm.matches;
let lastTouch = performance.now();
let lastFrame = 0;
let spun = 0;
let isAsked = false;
let matrix = null;

const VERTEX = `#version 300 es
layout(location = 0) in vec3 place;
layout(location = 1) in vec3 normal;
layout(location = 2) in vec3 paint;
uniform mat4 camera;
uniform vec3 moved;
uniform vec3 pivot;
uniform mat3 spin;
out vec3 at;
out vec3 facing;
out vec3 painted;
void main() {
  painted = paint;
  at = spin * (place - pivot) + pivot + moved;
  facing = spin * normal;
  gl_Position = camera * vec4(at, 1.0);
}`;

const FRAGMENT = `#version 300 es
precision highp float;
in vec3 at;
in vec3 facing;
in vec3 painted;
uniform vec3 eye;
uniform vec3 right;
uniform vec3 up;
uniform vec3 color;
uniform vec3 back;
uniform int finish;
uniform float faded;
uniform float lit;
out vec4 result;

// A studio around the model, for what shines: a light ceiling, a dark floor and two lamps.
vec3 studio(vec3 to) {
  float high = smoothstep(-0.5, 0.9, to.y);
  vec3 room = mix(vec3(0.10, 0.09, 0.09), vec3(0.72, 0.78, 0.84), high);
  room += vec3(1.5, 1.4, 1.25) * smoothstep(0.80, 0.95, dot(to, normalize(vec3(-0.6, 0.6, 0.55))));
  room += vec3(0.5, 0.65, 0.8) * smoothstep(0.75, 0.95, dot(to, normalize(vec3(0.9, 0.15, 0.2))));
  return room;
}

void main() {
  vec3 look = normalize(eye - at);
  vec3 n = normalize(facing);
  vec3 flat_side = cross(dFdx(at), dFdy(at));
  if (dot(flat_side, look) < 0.0) flat_side = -flat_side;
  if (dot(n, flat_side) < 0.0) n = -n;
  float facing_us = clamp(dot(n, look), 0.0, 1.0);
  // The lamps move with the viewer, so that no side is ever dark.
  vec3 forward = cross(right, up);
  vec3 key = normalize(-0.55 * right + 0.75 * up + 0.6 * forward);
  vec3 fill = normalize(0.9 * right + 0.1 * up + 0.45 * forward);
  float edge = pow(1.0 - facing_us, 4.0);
  vec3 shade = color * painted;
  vec3 base = shade * shade;
  vec3 light = vec3(1.0, 0.96, 0.9) * max(dot(n, key), 0.0) * 0.95
    + vec3(0.55, 0.7, 0.85) * max(dot(n, fill), 0.0) * 0.28
    + mix(vec3(0.22, 0.2, 0.19), vec3(0.42, 0.45, 0.48), n.y * 0.5 + 0.5);
  float gloss = pow(max(dot(n, normalize(key + look)), 0.0), 60.0);
  vec3 mirrored = reflect(-look, n);
  vec3 local = vec3(dot(mirrored, right), dot(mirrored, up), dot(mirrored, forward));
  vec3 seen;
  float alpha = 1.0;
  if (finish == 1) {
    seen = base * light;
  } else if (finish == 2) {
    seen = base * light * 0.45 + mix(base, vec3(1.0), 0.15 + 0.5 * edge) * studio(local) * 0.75;
  } else if (finish == 3) {
    seen = base * light + studio(local) * (0.08 + 0.5 * edge) + gloss;
    alpha = 0.34 + 0.5 * edge + 0.5 * gloss;
  } else if (finish == 4) {
    float core = facing_us * facing_us;
    seen = mix(base, vec3(1.0, 0.9, 0.6), core * 0.75) * 1.25;
    alpha = 0.10 + 0.72 * core;
  } else {
    seen = base * light + gloss * 0.45 + studio(local) * (0.03 + 0.25 * edge);
  }
  seen += vec3(1.0, 0.75, 0.5) * lit * (0.07 + 0.5 * edge);
  seen = mix(seen, back * back, faded * 0.72);
  alpha *= finish >= 3 ? 1.0 - 0.7 * faded : 1.0;
  seen = sqrt(clamp(seen, 0.0, 1.0));
  result = vec4(seen * alpha, alpha);
}`;

const SHADOW_FRAGMENT = `#version 300 es
precision highp float;
in vec3 at;
in vec3 facing;
uniform vec3 middle;
uniform float wide;
uniform float strong;
out vec4 result;
void main() {
  float far = length(at.xz - middle.xz) / wide;
  result = vec4(0.0, 0.0, 0.0, strong * pow(max(1.0 - far, 0.0), 2.0));
}`;

const FINISH = { plastic: 0, matte: 1, metal: 2, glass: 3, glow: 4 };

function link(vertex, fragment) {
  const made = gl.createProgram();
  for (const [kind, text] of [[gl.VERTEX_SHADER, vertex], [gl.FRAGMENT_SHADER, fragment]]) {
    const shader = gl.createShader(kind);
    gl.shaderSource(shader, text);
    gl.compileShader(shader);
    gl.attachShader(made, shader);
  }
  gl.linkProgram(made);
  if (!gl.getProgramParameter(made, gl.LINK_STATUS)) {
    throw new Error("The drawing program is not accepted: " + gl.getProgramInfoLog(made));
  }
  const places = {};
  const count = gl.getProgramParameter(made, gl.ACTIVE_UNIFORMS);
  for (let index = 0; index < count; index++) {
    const { name } = gl.getActiveUniform(made, index);
    places[name] = gl.getUniformLocation(made, name);
  }
  return { made, places };
}

// Vectors and matrices, as few as this needs.
const add = (a, b, by = 1) => [a[0] + b[0] * by, a[1] + b[1] * by, a[2] + b[2] * by];
const dot = (a, b) => a[0] * b[0] + a[1] * b[1] + a[2] * b[2];

function looking() {
  const [sy, cy, sp, cp] = [Math.sin(view.yaw), Math.cos(view.yaw), Math.sin(view.pitch), Math.cos(view.pitch)];
  return { back: [sy * cp, sp, cy * cp], right: [cy, 0, -sy], up: [-sy * sp, cp, -cy * sp] };
}

/// Where a part is now. Parts start a little after one another.
function shift(part, index) {
  const late = (index / Math.max(model.parts.length - 1, 1)) * 0.3;
  const t = Math.min(Math.max((apart - late) / (1 - 0.3), 0), 1);
  const eased = t * t * (3 - 2 * t);
  return part.apart.map((way) => way * eased);
}

/// How far away the eye has to be to see all of it, and the middle of it.
function framing(width, height) {
  let low = [Infinity, Infinity, Infinity];
  let high = [-Infinity, -Infinity, -Infinity];
  for (const part of model.parts) {
    for (let axis = 0; axis < 3; axis++) {
      low[axis] = Math.min(low[axis], part.low[axis] + part.moved[axis]);
      high[axis] = Math.max(high[axis], part.high[axis] + part.moved[axis]);
    }
  }
  const middle = low.map((number, axis) => (number + high[axis]) / 2);
  const wide = Math.hypot(high[0] - low[0], high[2] - low[2]) / 2;
  const tall = (high[1] - low[1]) / 2;
  const slope = Math.tan(FIELD / 2);
  // Room for the buttons and, when it is apart, for the names at the sides.
  const beside = canvas.clientWidth > 700 ? 1 - 0.22 * apart : 1;
  const radius = tall * Math.cos(view.pitch) + wide * Math.abs(Math.sin(view.pitch));
  const distance = Math.max((radius * 1.2) / slope, (wide * 1.05 * height) / (slope * width * beside)) + wide * 0.35;
  return { middle, distance: distance * view.zoom, low: low[1], wide };
}

function draw(now) {
  isAsked = false;
  if (!model || !gl || document.hidden) return;
  const passed = Math.min(now - lastFrame, 50) / 1000;
  lastFrame = now;
  const isAwake = !calm.matches && now - lastTouch < RESTS_AFTER;
  if (isAwake && isTurningAlone && chosen < 0) view.yaw += passed * 0.25;
  if (isAwake) spun += passed;
  apart += calm.matches ? apartGoal - apart : (apartGoal - apart) * (1 - Math.exp(-passed * 7));
  if (Math.abs(apartGoal - apart) < 0.001) apart = apartGoal;

  const sharp = Math.min(devicePixelRatio || 1, 2);
  const [width, height] = [canvas.clientWidth, canvas.clientHeight];
  if (!width || !height) return;
  const size = [Math.round(width * sharp), Math.round(height * sharp)];
  if (canvas.width !== size[0] || canvas.height !== size[1]) [canvas.width, canvas.height] = size;
  model.parts.forEach((part, index) => { part.moved = shift(part, index); });

  const { back, right, up } = looking();
  const { middle, distance, low, wide } = framing(width, height);
  // The buttons cover the lower end.
  const target = add(middle, up, -0.05 * distance * Math.tan(FIELD / 2));
  const eye = add(target, back, distance);
  const near = Math.max(distance - 6, 0.02);
  const far = distance + 8;
  const f = 1 / Math.tan(FIELD / 2);
  const rows = [
    [...right, -dot(right, eye)].map((n) => (n * f * height) / width),
    [...up, -dot(up, eye)].map((n) => n * f),
    [...back, -dot(back, eye)].map((n, i) => n * ((near + far) / (near - far)) + (i === 3 ? (2 * near * far) / (near - far) : 0)),
    [...back, -dot(back, eye)].map((n) => -n),
  ];
  matrix = { rows, eye, back, right, up, width, height, f };
  const camera = new Float32Array(16);
  rows.forEach((row, r) => row.forEach((number, c) => { camera[c * 4 + r] = number; }));

  gl.viewport(0, 0, ...size);
  gl.clearColor(0, 0, 0, 0);
  gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);
  gl.enable(gl.DEPTH_TEST);
  gl.enable(gl.BLEND);
  gl.blendFunc(gl.ONE, gl.ONE_MINUS_SRC_ALPHA);

  // The shadow on the ground, which is only there while it is seen from above.
  const still = new Float32Array([1, 0, 0, 0, 1, 0, 0, 0, 1]);
  if (view.pitch > 0) {
    gl.depthMask(false);
    gl.useProgram(shadow.made);
    gl.bindVertexArray(model.ground);
    gl.uniformMatrix4fv(shadow.places.camera, false, camera);
    gl.uniformMatrix3fv(shadow.places.spin, false, still);
    gl.uniform3f(shadow.places.pivot, 0, 0, 0);
    gl.uniform3f(shadow.places.moved, middle[0], low - 0.06, middle[2]);
    gl.uniform3fv(shadow.places.middle, middle);
    gl.uniform1f(shadow.places.wide, Math.min(wide * 1.25, 4));
    gl.uniform1f(shadow.places.strong, 0.34 * Math.min(view.pitch * 5, 1));
    gl.drawArrays(gl.TRIANGLES, 0, 6);
    gl.depthMask(true);
  }

  gl.useProgram(program.made);
  gl.bindVertexArray(model.array);
  const at = program.places;
  gl.uniformMatrix4fv(at.camera, false, camera);
  gl.uniform3fv(at.eye, eye);
  gl.uniform3fv(at.right, right);
  gl.uniform3fv(at.up, up);
  gl.uniform3fv(at.back, backColor);
  const depth = (part) => dot(add(add(part.middle, part.moved), eye, -1), back);
  const order = model.parts.map((_, index) => index);
  const isClear = (index) => FINISH[model.parts[index].finish] >= 3;
  order.sort((a, b) => isClear(a) - isClear(b) || depth(model.parts[a]) - depth(model.parts[b]));
  for (const index of order) {
    const part = model.parts[index];
    gl.depthMask(!isClear(index));
    gl.uniform3fv(at.color, part.color);
    gl.uniform1i(at.finish, FINISH[part.finish]);
    gl.uniform1f(at.faded, chosen >= 0 && chosen !== index ? 1 : 0);
    gl.uniform1f(at.lit, index === under || index === chosen ? 1 : 0);
    gl.uniform3fv(at.moved, part.moved);
    gl.uniform3fv(at.pivot, part.spin ? part.spin[2] : [0, 0, 0]);
    gl.uniformMatrix3fv(at.spin, false, part.spin ? spinning(part.spin) : still);
    gl.drawElements(gl.TRIANGLES, part.count, gl.UNSIGNED_INT, part.first * 4);
  }
  gl.depthMask(true);
  name(width, height);

  const isMoving = apart !== apartGoal || (isAwake && (model.spins || (isTurningAlone && chosen < 0)));
  if (isMoving) ask();
}

function spinning([axis, speed]) {
  const angle = (spun * speed * Math.PI) / 180;
  const [s, c] = [Math.sin(angle), Math.cos(angle)];
  return new Float32Array([
    [1, 0, 0, 0, c, s, 0, -s, c],
    [c, 0, -s, 0, 1, 0, s, 0, c],
    [c, s, 0, -s, c, 0, 0, 0, 1],
  ][axis]);
}

function ask() {
  if (!isAsked) {
    isAsked = true;
    requestAnimationFrame(draw);
  }
}

function touched() {
  lastTouch = performance.now();
  ask();
}

function project(point) {
  const [x, y, , w] = matrix.rows.map((row) => dot(row, point) + row[3]);
  return [((x / w + 1) / 2) * matrix.width, ((1 - y / w) / 2) * matrix.height];
}

/// Puts the names beside the model, each with a line to its part, without covering each other.
function name(width, height) {
  const shown = [];
  model.parts.forEach((part, index) => {
    const isShown = index === chosen || (chosen < 0 && (index === under || (apartGoal > 0.35 && apart > 0.35 && width > 560)));
    part.sign.hidden = !isShown;
    part.line.style.display = isShown ? "" : "none";
    part.dot.style.display = isShown ? "" : "none";
    if (!isShown) return;
    part.sign.className = index === chosen ? "chosen" : "";
    const [x, y] = project(add(part.label, part.moved));
    shown.push({ part, x, y });
  });
  const sides = [[], []];
  // As many on each side, so that neither gets too long.
  shown.sort((a, b) => a.x - b.x);
  shown.forEach((one, index) => sides[shown.length > 1 ? +(index >= shown.length / 2) : +(one.x > width / 2)].push(one));
  const STEP = 27;
  sides.forEach((side, isRight) => {
    side.sort((a, b) => a.y - b.y);
    let free = 16;
    side.forEach((one, index) => {
      const latest = height - 96 - (side.length - index - 1) * STEP;
      one.top = Math.max(Math.min(Math.max(one.y - 13, free), latest), 8);
      free = one.top + STEP;
      const { part, x, y, top } = one;
      const long = part.sign.offsetWidth;
      const left = isRight ? width - long - 18 : 18;
      part.sign.style.transform = `translate(${left.toFixed(1)}px, ${top.toFixed(1)}px)`;
      const edge = isRight ? left : left + long;
      const bend = edge + (isRight ? -18 : 18);
      part.line.setAttribute("d", `M${edge} ${top + 12}H${bend}L${x.toFixed(1)} ${y.toFixed(1)}`);
      part.dot.setAttribute("cx", x.toFixed(1));
      part.dot.setAttribute("cy", y.toFixed(1));
    });
  });
}

/// The part at a place in the window, or -1. Parts that spin are close enough to where they rest.
function hit(x, y) {
  if (!matrix) return -1;
  const { eye, back, right, up, width, height, f } = matrix;
  let way = back.map((n) => -n * f);
  way = add(way, right, ((x / width) * 2 - 1) * (width / height));
  way = add(way, up, 1 - (y / height) * 2);
  let [best, nearest] = [-1, Infinity];
  const { vertices, corners } = model;
  model.parts.forEach((part, index) => {
    const [ox, oy, oz] = add(eye, part.moved, -1);
    // First the box around it.
    let [enter, leave] = [0, nearest];
    [ox, oy, oz].forEach((from, axis) => {
      const a = (part.low[axis] - from) / way[axis];
      const b = (part.high[axis] - from) / way[axis];
      enter = Math.max(enter, Math.min(a, b));
      leave = Math.min(leave, Math.max(a, b));
    });
    if (enter > leave) return;
    const [wx, wy, wz] = way;
    for (let i = part.first; i < part.first + part.count; i += 3) {
      const [a, b, c] = [corners[i] * 6, corners[i + 1] * 6, corners[i + 2] * 6];
      const ax = vertices[a], ay = vertices[a + 1], az = vertices[a + 2];
      const ux = vertices[b] - ax, uy = vertices[b + 1] - ay, uz = vertices[b + 2] - az;
      const vx = vertices[c] - ax, vy = vertices[c + 1] - ay, vz = vertices[c + 2] - az;
      const px = wy * vz - wz * vy, py = wz * vx - wx * vz, pz = wx * vy - wy * vx;
      const size = ux * px + uy * py + uz * pz;
      if (size > -1e-12 && size < 1e-12) continue;
      const sx = ox - ax, sy = oy - ay, sz = oz - az;
      const p = (sx * px + sy * py + sz * pz) / size;
      if (p < 0 || p > 1) continue;
      const qx = sy * uz - sz * uy, qy = sz * ux - sx * uz, qz = sx * uy - sy * ux;
      const q = (wx * qx + wy * qy + wz * qz) / size;
      if (q < 0 || p + q > 1) continue;
      const far = (vx * qx + vy * qy + vz * qz) / size;
      if (far > 0 && far < nearest) [best, nearest] = [index, far];
    }
  });
  return best;
}

function choose(index) {
  if (model.is_figure) return;
  chosen = index === chosen ? -1 : index;
  model.parts.forEach((part, other) => {
    const isChosen = other === chosen;
    part.row.className = isChosen ? "chosen" : "";
    part.button.setAttribute("aria-expanded", isChosen);
    part.text.hidden = !isChosen;
  });
  if (chosen >= 0) model.parts[chosen].row.scrollIntoView({ block: "nearest" });
  touched();
}

function pull(to) {
  if (model.is_figure) return;
  apartGoal = Math.min(Math.max(to, 0), 1);
  $("apart").value = Math.round(apartGoal * 100);
  $("toggle").textContent = apartGoal > 0.5 ? "Put together" : "Take apart";
  touched();
}

function turn(yaw, pitch) {
  isTurningAlone = false;
  view.yaw += yaw;
  view.pitch = Math.min(Math.max(view.pitch + pitch, -1.5), 1.5);
  touched();
}

function zoom(by) {
  view.zoom = Math.min(Math.max(view.zoom * by, 0.25), 2.5);
  touched();
}

function listen() {
  let held = null;
  let looked = 0;
  const place = (event) => {
    const box = canvas.getBoundingClientRect();
    return [event.clientX - box.left, event.clientY - box.top];
  };
  canvas.addEventListener("pointerdown", (event) => {
    if (event.button !== 0) return;
    held = { x: event.clientX, y: event.clientY, far: 0 };
    canvas.setPointerCapture?.(event.pointerId);
    canvas.className = "turning";
  });
  canvas.addEventListener("pointermove", (event) => {
    if (held) {
      const [x, y] = [event.clientX - held.x, event.clientY - held.y];
      held = { x: event.clientX, y: event.clientY, far: held.far + Math.abs(x) + Math.abs(y) };
      turn(-x * 0.008, y * 0.008);
    } else if (event.timeStamp - looked > 60) {
      looked = event.timeStamp;
      const found = model.is_figure ? -1 : hit(...place(event));
      if (found !== under) {
        under = found;
        ask();
      }
    }
  });
  const release = (event) => {
    if (held && held.far < 5 && event.type === "pointerup") {
      const found = hit(...place(event));
      if (found >= 0) choose(found);
      else if (chosen >= 0) choose(chosen);
    }
    held = null;
    canvas.className = "";
  };
  canvas.addEventListener("pointerup", release);
  canvas.addEventListener("pointercancel", release);
  canvas.addEventListener("pointerleave", () => {
    under = -1;
    ask();
  });
  canvas.addEventListener("wheel", (event) => {
    event.preventDefault();
    zoom(Math.exp(Math.min(Math.max(event.deltaY, -120), 120) * 0.0015));
  }, { passive: false });
  canvas.addEventListener("keydown", (event) => {
    const keys = {
      ArrowLeft: () => turn(-0.12, 0),
      ArrowRight: () => turn(0.12, 0),
      ArrowUp: () => turn(0, 0.12),
      ArrowDown: () => turn(0, -0.12),
      "+": () => zoom(0.9),
      "=": () => zoom(0.9),
      "-": () => zoom(1.1),
      " ": () => pull(apartGoal > 0.5 ? 0 : 1),
      Escape: () => chosen >= 0 && choose(chosen),
    };
    if (event.ctrlKey || event.metaKey || event.altKey || !keys[event.key]) return;
    event.preventDefault();
    keys[event.key]();
  });
  $("toggle").addEventListener("click", () => pull(apartGoal > 0.5 ? 0 : 1));
  $("apart").addEventListener("input", (event) => pull(event.target.value / 100));
  $("reset").addEventListener("click", () => {
    Object.assign(view, START);
    isTurningAlone = !calm.matches;
    if (chosen >= 0) choose(chosen);
    pull(0);
  });
  addEventListener("resize", ask);
  document.addEventListener("visibilitychange", ask);
  const theme = matchMedia("(prefers-color-scheme: dark)");
  const color = () => {
    backColor = theme.matches ? [0.1, 0.17, 0.18] : [0.93, 0.93, 0.9];
    ask();
  };
  theme.addEventListener("change", color);
  color();
  canvas.addEventListener("webglcontextlost", (event) => {
    event.preventDefault();
    gl = null;
  });
  canvas.addEventListener("webglcontextrestored", prepare);
}
let backColor = [0.93, 0.93, 0.9];

/// What the graphics card needs.
function prepare() {
  gl = canvas.getContext("webgl2", { antialias: true, alpha: true, premultipliedAlpha: true });
  if (!gl) {
    throw new Error("This model needs 3D graphics, which are switched off or missing here. You can switch them on under Settings, as “3D graphics (WebGL)”.");
  }
  program = link(VERTEX, FRAGMENT);
  shadow = link(VERTEX, SHADOW_FRAGMENT);
  const fill = (data, target, stride) => {
    gl.bindBuffer(target, gl.createBuffer());
    gl.bufferData(target, data, gl.STATIC_DRAW);
    if (!stride) return;
    gl.enableVertexAttribArray(0);
    gl.vertexAttribPointer(0, 3, gl.FLOAT, false, stride, 0);
  };
  model.ground = gl.createVertexArray();
  gl.bindVertexArray(model.ground);
  fill(new Float32Array([-4, 0, -4, 4, 0, -4, 4, 0, 4, -4, 0, -4, 4, 0, 4, -4, 0, 4]), gl.ARRAY_BUFFER, 12);
  model.array = gl.createVertexArray();
  gl.bindVertexArray(model.array);
  fill(model.vertices, gl.ARRAY_BUFFER, 24);
  gl.enableVertexAttribArray(1);
  gl.vertexAttribPointer(1, 3, gl.FLOAT, false, 24, 12);
  fill(model.corners, gl.ELEMENT_ARRAY_BUFFER);
  // White leaves the color of the part as it is.
  gl.vertexAttrib3f(2, 1, 1, 1);
  if (model.is_figure) {
    gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
    gl.bufferData(gl.ARRAY_BUFFER, model.paint, gl.STATIC_DRAW);
    gl.enableVertexAttribArray(2);
    gl.vertexAttribPointer(2, 4, gl.UNSIGNED_BYTE, true, 4, 0);
  }
  ask();
}

/// Splits what the browser sends. `Built::to_bytes` says how it is laid out.
function read(bytes) {
  const [length, count] = new Uint32Array(bytes, 0, 2);
  const about = JSON.parse(new TextDecoder().decode(new Uint8Array(bytes, 8, length)));
  const vertices = new Float32Array(bytes, 8 + length, count * 6);
  const used = about.parts.reduce((sum, part) => sum + part.count, 0);
  const corners = new Uint32Array(bytes, 8 + length + count * 24, used);
  const paint = new Uint8Array(bytes, 8 + length + count * 24 + used * 4);
  for (const part of about.parts) {
    part.low = [Infinity, Infinity, Infinity];
    part.high = [-Infinity, -Infinity, -Infinity];
    for (let i = part.first; i < part.first + part.count; i++) {
      for (let axis = 0; axis < 3; axis++) {
        const number = vertices[corners[i] * 6 + axis];
        if (number < part.low[axis]) part.low[axis] = number;
        if (number > part.high[axis]) part.high[axis] = number;
      }
    }
  }
  return { ...about, vertices, corners, paint, spins: about.parts.some((part) => part.spin) };
}

function list() {
  document.title = `${model.title} in 3D`;
  $("title").textContent = model.title;
  $("about").textContent = model.about;
  $("simplified").textContent = model.simplified;
  $("origin").textContent = ORIGIN[made?.maker ?? "ready"];
  $("kind").textContent = model.is_figure ? "Only how it looks" : "With its parts";
  $("kind").className = model.is_figure ? "looks" : "";
  $("kind").hidden = !made;
  canvas.setAttribute("aria-label", `3D model: ${model.title}. Arrow keys turn it${model.is_figure ? "" : ", space takes it apart"}.`);
  if (model.is_figure) {
    for (const id of ["toggle", "apart", "inside"]) $(id).hidden = true;
    return;
  }
  const make = (kind, parent, text = "") => {
    const made = document.createElement(kind);
    made.textContent = text;
    parent.append(made);
    return made;
  };
  const draw = (kind) => $("lines").appendChild(document.createElementNS("http://www.w3.org/2000/svg", kind));
  model.parts.forEach((part, index) => {
    part.row = make("li", $("parts"));
    part.button = make("button", part.row);
    part.button.type = "button";
    part.button.setAttribute("aria-expanded", "false");
    make("i", part.button).style.backgroundColor = `rgb(${part.color.map((n) => Math.round(n * 255))})`;
    make("span", part.button, part.name);
    part.text = make("p", part.row, part.note);
    part.text.hidden = true;
    part.button.addEventListener("click", () => choose(index));
    part.sign = make("span", $("labels"), part.name);
    part.sign.hidden = true;
    part.line = draw("path");
    part.dot = draw("circle");
    part.dot.setAttribute("r", 3);
  });
}

const ORIGIN = {
  ready: "This model comes with Sanderling and was written by an AI. Check it against your textbook before you rely on it.",
  large: "An AI wrote this model just now, from the words you selected. Parts can be wrong or missing. Check it against your textbook before you rely on it.",
  local: "A small AI on your computer guessed what this looks like, from the words you selected. Shapes, colors and details can be wrong, and it does not show what is inside. Please do not learn from it how the thing is built.",
};
const WAITING = {
  large: "An AI is writing the parts. This can take a minute or two.",
  local: "Your computer is making it, without sending your words anywhere.",
};
const ASKS_EVERY = 400;

/// What the browser says about a model that was made from words. Nothing for one that is ready.
let made = null;

/// Waits until the model is there, and shows how far it is.
async function wait() {
  for (;;) {
    const answer = await fetch(`/state${location.pathname}`).catch(() => null);
    if (!answer?.ok) throw new Plain("This model is gone. Models made from your words are not kept after you close them.");
    made = await answer.json();
    if (made.state === "failed") throw new Plain(made.why);
    if (made.state === "ready") break;
    document.title = `Making ${made.words} in 3D`;
    $("wish").textContent = made.words;
    $("doing").textContent = WAITING[made.maker];
    const bar = $("share");
    if (made.share === null) bar.removeAttribute("value");
    else bar.value = made.share;
    $("waiting").hidden = false;
    await new Promise((resolve) => setTimeout(resolve, ASKS_EVERY));
  }
  $("waiting").hidden = true;
}

/// A reason that is fit for the page.
class Plain extends Error {}

async function start() {
  const isMade = location.pathname.startsWith("/made/");
  document.body.className = "waits";
  if (isMade) await wait();
  const answer = await fetch(`/data${location.pathname}`);
  model = read(await answer.arrayBuffer());
  list();
  document.body.className = "";
  listen();
  prepare();
}

start().catch((error) => {
  console.error(error);
  $("waiting").hidden = true;
  if (!model) document.title = made?.words ?? "3D model";
  $("trouble").textContent = model || error instanceof Plain ? error.message : "This model could not be opened.";
  $("trouble").hidden = false;
  $("controls").hidden = true;
});
