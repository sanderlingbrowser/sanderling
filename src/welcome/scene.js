// The place behind the question. It is there for the look only: the page is complete without it, and
// it comes once everything else is shown.
"use strict";

/** See `look` in scene.frag. The colors are those at the top of the sky, at the horizon, and so on. */
const SCENES = {
  morning: {
    high: "#5b87b8", low: "#ffd2ae", sun: "#ffe2b0", cloud: "#ffe9dc", deep: "#2c6279", shallow: "#7fb9bb",
    sand: "#e6c299", hills: "#596f8c", cover: .42, size: .035, swell: .45, glow: .95, mist: .35, x: .1, y: .47, rays: .4,
  },
  night: {
    high: "#0b1030", low: "#3a4470", sun: "#f6efd9", cloud: "#3c5074", deep: "#0b2038", shallow: "#2b5570",
    sand: "#5b5660", hills: "#26304f", cover: .18, stars: 1, size: .03, swell: .35, glow: .6, mist: .25, x: .14, y: .84, moon: 1,
  },
  lake: {
    high: "#3c4a86", low: "#ffb98a", sun: "#ffcf8e", cloud: "#ffb39c", deep: "#1d3f58", shallow: "#4d8f96",
    sand: "#8d8a66", hills: "#56566c", cover: .38, stars: .25, size: .03, swell: .08, glow: .8, mist: .35, x: .82, y: .47, rays: .4,
    peaks: .55, rough: 1, snow: .35, trees: .85, meadow: .9, flowers: .3,
  },
  meadow: {
    high: "#3f86c6", low: "#d9e9ee", sun: "#fff3d2", cloud: "#ffffff", deep: "#17606f", shallow: "#5cc3bd",
    sand: "#b0b070", hills: "#5b6a6c", cover: .45, size: .03, swell: .4, glow: .6, mist: .25, x: .12, y: .8,
    peaks: .6, rough: 1, snow: .28, trees: .9, dry: 1, meadow: 1, flowers: 1,
  },
};

/** The numbers of a scene as the shader takes them: twelve times four, and three streaks of none. */
function look(scene) {
  const color = (text) => [1, 3, 5].map((at) => parseInt(text.slice(at, at + 2), 16) / 255);
  const { high, low, sun, cloud, deep, shallow, sand, hills } = scene;
  const of = (name) => scene[name] ?? 0;
  return [
    ...color(high), of("cover"), ...color(low), of("stars"), ...color(sun), of("size"), ...color(cloud), of("rain"),
    ...color(deep), of("swell"), ...color(shallow), of("glow"), ...color(sand), of("mist"), ...color(hills), 2.2,
    of("x"), of("y"), of("rays"), of("moon"), of("peaks"), of("rough"), of("stepped"), of("snow"),
    of("dry"), of("meadow"), of("flowers"), of("trees"), of("leaves"), of("city"), of("snowfall"), of("sparks"),
    ...Array(36).fill(0),
  ];
}

const scenery = {
  canvas: document.getElementById("scene"),
  before: document.getElementById("before"),
  /** Of a picture's pixels to those of the screen. */
  sharpness: 1,
  moves: !matchMedia("(prefers-reduced-motion: reduce)").matches,
  name: "morning",

  async start() {
    const gl = this.canvas.getContext("webgl2", { alpha: false, antialias: false, failIfMajorPerformanceCaveat: true });
    if (!gl) return;
    this.gl = gl;
    const source = await (await fetch("/scene.frag")).text();
    const compile = (kind, text) => {
      const shader = gl.createShader(kind);
      gl.shaderSource(shader, text);
      gl.compileShader(shader);
      return shader;
    };
    const corners = "#version 300 es\nvoid main() { gl_Position = vec4(gl_VertexID == 1 ? 3. : -1., gl_VertexID == 2 ? 3. : -1., 0, 1); }";
    const program = (defines) => {
      const made = gl.createProgram();
      gl.attachShader(made, compile(gl.VERTEX_SHADER, corners));
      gl.attachShader(made, compile(gl.FRAGMENT_SHADER, `#version 300 es\nprecision highp float;\n${defines}#define DETAIL 1\n${source}`));
      gl.linkProgram(made);
      return made;
    };
    this.land = program("#define LAND\n");
    this.whole = program("");
    // Asking earlier would wait for the compiler, and hold up the page.
    const parallel = gl.getExtension("KHR_parallel_shader_compile");
    while (parallel && !gl.getProgramParameter(this.whole, parallel.COMPLETION_STATUS_KHR)) {
      await new Promise((done) => setTimeout(done, 30));
    }
    if (![this.land, this.whole].every((one) => gl.getProgramParameter(one, gl.LINK_STATUS))) return;
    this.texture = gl.createTexture();
    this.target = gl.createFramebuffer();
    this.isReady = true;
    addEventListener("resize", () => this.prepare());
    this.prepare();
    this.canvas.className = "shown";
    this.touched = performance.now();
    for (const kind of ["pointermove", "keydown"]) {
      addEventListener(kind, () => {
        this.touched = performance.now();
        if (this.rests) this.run();
      });
    }
    this.run();
  },

  /** Begins to move, or goes on. */
  run() {
    this.rests = false;
    this.last = undefined;
    if (this.moves) requestAnimationFrame((now) => this.move(now));
  },

  pause(isPaused) {
    this.moves = !isPaused;
    this.touched = performance.now();
    this.run();
  },

  /** What does not move, and a first picture. */
  prepare() {
    const { gl, canvas } = this;
    const scale = Math.min(devicePixelRatio, 1.5) * this.sharpness;
    canvas.width = Math.max(1, Math.round(innerWidth * scale));
    canvas.height = Math.max(1, Math.round(innerHeight * scale));
    const height = Math.ceil(canvas.height * .6);
    gl.bindTexture(gl.TEXTURE_2D, this.texture);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, canvas.width, height, 0, gl.RGBA, gl.UNSIGNED_BYTE, null);
    for (const side of [gl.TEXTURE_MIN_FILTER, gl.TEXTURE_MAG_FILTER]) gl.texParameteri(gl.TEXTURE_2D, side, gl.LINEAR);
    for (const side of [gl.TEXTURE_WRAP_S, gl.TEXTURE_WRAP_T]) gl.texParameteri(gl.TEXTURE_2D, side, gl.CLAMP_TO_EDGE);
    gl.bindFramebuffer(gl.FRAMEBUFFER, this.target);
    gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, this.texture, 0);
    this.draw(this.land, height);
    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
    this.draw(this.whole, canvas.height);
  },

  draw(program, height) {
    const { gl, canvas } = this;
    gl.useProgram(program);
    gl.viewport(0, 0, canvas.width, height);
    gl.uniform2f(gl.getUniformLocation(program, "size"), canvas.width, canvas.height);
    gl.uniform1f(gl.getUniformLocation(program, "time"), 37 + (this.time ?? 0) / 1000);
    gl.uniform4fv(gl.getUniformLocation(program, "look"), look(SCENES[this.name]));
    gl.drawArrays(gl.TRIANGLES, 0, 3);
  },

  /** Thirty pictures a second are enough for waves. Where they take too long, it gets coarser and
   * then stays still. */
  move(now) {
    if (!this.moves) return;
    // Nobody is there to see it.
    if (now - this.touched > 60000) {
      this.rests = true;
      return;
    }
    const since = now - (this.last ?? now);
    if (this.last === undefined || since >= 30) {
      this.slow = since > 50 ? (this.slow ?? 0) + 1 : Math.max(0, (this.slow ?? 0) - .2);
      this.last = now;
      if (this.slow > 8) {
        if (this.sharpness < 1) {
          this.moves = false;
          this.stopped?.();
          return;
        }
        this.sharpness = .6;
        this.slow = 0;
        this.prepare();
      }
      this.time = (this.time ?? 0) + Math.min(since, 50);
      this.draw(this.whole, this.canvas.height);
    }
    requestAnimationFrame((next) => this.move(next));
  },

  /** Goes to another place, over the picture of the one before. */
  go(name) {
    document.documentElement.classList.toggle("night", name === "night");
    if (name === this.name) return;
    if (!this.isReady) {
      this.name = name;
      return;
    }
    const { canvas, before } = this;
    before.width = canvas.width;
    before.height = canvas.height;
    // Its content is only there right after drawing.
    this.draw(this.whole, canvas.height);
    before.getContext("2d").drawImage(canvas, 0, 0);
    this.name = name;
    before.className = "shown";
    this.prepare();
    requestAnimationFrame(() => requestAnimationFrame(() => (before.className = "")));
  },
};
