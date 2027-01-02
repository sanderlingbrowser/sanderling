"""The page of try.sh, and what takes its answer: `try.py PORT ANSWER FILM`."""

import json
import re
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

PORT, ANSWER, FILM = int(sys.argv[1]), Path(sys.argv[2]), Path(sys.argv[3]).read_bytes()

PAGE = r"""<!DOCTYPE html><title>Does it work</title><body style="font: 20px sans-serif">
<h1>Sanderling on this computer</h1><p>Latin, Ελληνικά, Кириллица</p>
<video src=/film.mp4 autoplay muted loop width=400></video>
<canvas id=c width=300 height=200></canvas><pre id=log></pre><script>
const $ = (name) => document.querySelector(name), wait = (ms) => new Promise((done) => setTimeout(done, ms));
function webgl() {
    const gl = $('#c').getContext('webgl');
    if (!gl) return 'none';
    const program = gl.createProgram();
    for (const [kind, text] of [[gl.VERTEX_SHADER, 'attribute vec2 p; void main() { gl_Position = vec4(p, 0, 1); }'],
        [gl.FRAGMENT_SHADER, 'precision mediump float; uniform vec4 c; void main() { gl_FragColor = c; }']]) {
        const shader = gl.createShader(kind);
        gl.shaderSource(shader, text); gl.compileShader(shader); gl.attachShader(program, shader);
    }
    gl.linkProgram(program); gl.useProgram(program);
    gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW);
    gl.enableVertexAttribArray(0); gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0);
    gl.uniform4f(gl.getUniformLocation(program, 'c'), 0, 1, 0, 1);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
    const pixel = new Uint8Array(4);
    gl.readPixels(9, 9, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, pixel);
    return String(pixel) === '0,255,0,255' ? 'draws' : 'drew ' + pixel;
}
// Hot enough for the compiler that makes machine code, and with garbage to collect.
function scripts() {
    let sum = 0, kept = [];
    for (let i = 0; i < 3e6; i++) {
        const thing = { i, half: i / 2, name: i % 1000 ? '' : 'n' + i };
        sum += thing.half + thing.name.length;
        if (i % 100 === 0) kept[i / 100 % 5000] = thing;
    }
    return sum + kept.length;
}
async function wasm() {
    // (func (param i32) (result i32) adds the numbers up to the parameter in a loop)
    const bytes = new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0, 1, 6, 1, 96, 1, 127, 1, 127, 3, 2, 1, 0, 7, 5, 1, 1, 115, 0, 0,
        10, 30, 1, 28, 1, 1, 127, 3, 64, 32, 1, 32, 0, 106, 33, 1, 32, 0, 65, 1, 107, 34, 0, 13, 0, 11, 32, 1, 11]);
    bytes[28] = bytes.length - 29; bytes[30] = bytes.length - 31;
    const { instance } = await WebAssembly.instantiate(bytes);
    return instance.exports.s(100000);
}
(async () => {
    const found = {};
    const tries = { webgl, scripts, wasm };
    for (const name in tries) try { found[name] = await tries[name](); } catch (error) { found[name] = String(error); }
    const start = performance.now(); scripts(); found.scriptMs = Math.round(performance.now() - start);
    for (let i = 0; i < 40 && !($('video').currentTime > 0.5); i++) await wait(500);
    found.film = $('video').currentTime; found.filmError = $('video').error?.message ?? null;
    found.agent = navigator.userAgent; found.platform = navigator.platform;
    found.ok = found.webgl === 'draws' && found.film > 0.5 && found.wasm === (100000 * 100001 / 2 | 0)
        && found.scripts === 2249999277887;
    $('#log').textContent = JSON.stringify(found, null, 1);
    await wait(500);
    await fetch('/answer', { method: 'POST', body: JSON.stringify(found) });
})();
</script>"""


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_):
        pass

    def answer(self, kind, body, status=200, **headers):
        self.send_response(status)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        for name, value in headers.items():
            self.send_header(name.replace("_", "-"), value)
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.path == "/":
            self.answer("text/html; charset=utf-8", PAGE.encode())
        elif self.path == "/film.mp4":
            part = re.match(r"bytes=(\d+)-(\d*)", self.headers.get("Range", ""))
            if not part:
                return self.answer("video/mp4", FILM, Accept_Ranges="bytes")
            first = int(part[1])
            last = min(int(part[2] or len(FILM) - 1), len(FILM) - 1)
            place = f"bytes {first}-{last}/{len(FILM)}"
            self.answer("video/mp4", FILM[first : last + 1], 206, Content_Range=place, Accept_Ranges="bytes")
        else:
            self.answer("text/plain", b"", 404)

    def do_POST(self):
        found = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        ANSWER.write_text(json.dumps(found, indent=1))
        self.answer("text/plain", b"")


ThreadingHTTPServer(("127.0.0.1", PORT), Handler).serve_forever()
