"""Exercise one changing ordinary JavaScript call site on the exact product build."""
from http.server import HTTPServer
import json
import os
from pathlib import Path
import subprocess
import threading

from bench_jit import Page

PAGE = b"""<!doctype html><title>pending</title><iframe id="realm" src="/child"></iframe><script>
addEventListener("load", () => {
  try {
    let checks = 0;
    function eq(value, expected) {
      if (!Object.is(value, expected)) throw Error("check " + checks + ": " + String(value));
      ++checks;
    }
    function site(fn, a, b) { return fn(a, b); }
    const other = document.getElementById("realm").contentWindow;
    let conversions = 0, traps = 0;
    const boxed = { valueOf() { ++conversions; return -2; } };
    const proxy = new Proxy((v) => v, { apply(target, receiver, args) { ++traps; return args[1]; } });
    function script(a, b) { return a - b; }
    class Fresh {}
    // Try a quick native, other native identities, a different realm, declined
    // coercion, then arbitrary JS at the very same bytecode PC.
    for (let pass = 0; pass < 12; ++pass) {
      for (let i = 0; i < 16; ++i) eq(site(Math.atan2, 0, 1), 0);
      eq(site(Math.atan2, -0, 1), -0);
      eq(site(Math.max, 2, 3), 3);
      eq(site(Math.max, boxed, 3), 3);
      eq(site(script, 9, 4), 5);
      eq(site(script.bind(undefined, 20), 3, 10), 17);
      eq(site(proxy, 6, 8), 8);
      eq(site(other.Math.max, -4, -2), -2);
      const value = site(other.makeForeign, 17, 6);
      eq(Object.getPrototypeOf(value), other.Object.prototype);
      eq(value.value, 23);
      let thrown;
      try { site(Fresh, 2, 3); } catch (error) { thrown = error; }
      eq(thrown instanceof TypeError, true);
      try { site(other.alwaysThrows, 0, 0); } catch (error) { thrown = error; }
      eq(thrown instanceof other.RangeError, true);
    }
    eq(conversions, 12);
    eq(traps, 12);
    document.title = JSON.stringify({ checks, conversions, traps });
  } catch (error) { document.title = "failed " + error; }
});
</script>"""
CHILD = b"""<!doctype html><script>
function makeForeign(a,b) { return {value:a+b}; }
function alwaysThrows() { throw new RangeError("foreign"); }
</script>"""


def main():
    assert os.environ["RUNNER_ENVIRONMENT"]=="github-hosted"
    out = Path("results")
    app = Path("app/sanderling").resolve()
    with HTTPServer(("127.0.0.1",0),Page) as server:
        server.pages={"/check":PAGE,"/child":CHILD}
        url=f"http://127.0.0.1:{server.server_port}/check"
        threading.Thread(target=server.serve_forever,daemon=True).start()
        for run in range(3):
            env=dict(os.environ,SANDERLING_PAGE_ERRORS=str((out/f"pages-{run}.log").resolve()))
            with (out/f"browser-{run}.log").open("w") as errors:
                proc=subprocess.run([app,"--measure",url],env=env,stdout=subprocess.PIPE,stderr=errors,text=True,timeout=45,check=True)
            rows=[json.loads(s) for s in proc.stdout.splitlines() if s.lstrip().startswith("{")]
            assert len(rows)==1 and rows[0]["url"]==url and json.loads(rows[0]["title"])=={"checks":326,"conversions":12,"traps":12},rows
            (out/f"measure-{run}.json").write_text(json.dumps(rows[0],indent=2))
            assert "panicked at" not in "".join(p.read_text(errors="replace") for p in out.glob(f"*-{run}.log"))
        server.shutdown()


if __name__=="__main__":main()
