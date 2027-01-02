"""Return to the exact business page three times in one normal browser and retain its ordinary JIT counters."""
from http.server import ThreadingHTTPServer
import hashlib
import json
import os
from pathlib import Path
import subprocess
import threading
from urllib.parse import urlsplit

import bench_engine
from bench_jit import Page
from count_pr9_shelf33 import checked_title, counters, save
from preview33_release import PREVIEW33_INPUTS


def visit(exe, folder, page, same_origin):
    original, _, expected = bench_engine.workload(page)
    finished = threading.Event()
    milestones = []
    class Handler(Page):
        def do_GET(self):
            path = urlsplit(self.path).path
            if path == "/hold":
                if not finished.wait(25):
                    return self.send_error(504)
            elif path.startswith("/read/"):
                milestones.append(dict(step=path, counts=counters(folder)))
            elif path == "/complete":
                finished.set()
            self.path = path
            return super().do_GET()

    with ThreadingHTTPServer(("127.0.0.1",0), Handler) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        port = server.server_port
        child_origin = f"http://127.0.0.1:{port}"
        top_origin = child_origin if same_origin else f"http://localhost:{port}"
        # The wrapper reads the title of the unmodified business iframe. Keeping a parent on
        # the child's own site gives the process somewhere to survive between the three visits.
        child = (f'<iframe src="/suite" onload=\'parent.postMessage(this.contentDocument.title,'
                 f'{json.dumps(top_origin)})\'></iframe>').encode()
        controller = """
<!doctype html><img src="/hold"><script>
(async () => {
    const answers = [];
    const wait = ms => new Promise(resolve => setTimeout(resolve, ms));
    try {
        for (let index = 0; index < 3; ++index) {
            const child = document.createElement("iframe");
            const answer = new Promise(resolve => {
                function receive(e) {
                    if (e.origin === ORIGIN && e.source === child.contentWindow) {
                        removeEventListener("message", receive);
                        resolve(e.data);
                    }
                }
                addEventListener("message", receive);
            });
            child.src = ORIGIN + "/child";
            document.body.appendChild(child);
            answers.push(await answer);
            await wait(900);
            child.remove();
            await wait(300);
            await fetch("/read/" + index);
        }
        document.title = JSON.stringify(answers);
    } catch (error) {
        document.title = "error " + error;
    }
    await fetch("/complete");
})();
</script>""".replace("ORIGIN", json.dumps(child_origin)).encode()
        server.pages = {"/suite":original, "/child":child, "/return":controller,
                        "/hold":b"x", "/complete":b"done", **{f"/read/{i}":b"saved" for i in range(3)}}
        env = dict(os.environ,SANDERLING_MACHINE_CODE_COUNTS="1",
                   SANDERLING_PAGE_ERRORS=str((folder/"pages.log").resolve()))
        try:
            with (folder/"browser.log").open("w") as log:
                result = subprocess.run([exe,"--measure",top_origin+"/return"],env=env,text=True,
                                        stdout=subprocess.PIPE,stderr=log,check=True,timeout=45)
            measured = json.loads(result.stdout)
            titles = json.loads(measured["title"])
            if len(titles) != 3 or len(milestones) != 3:
                raise ValueError("incomplete three-visit run")
            for title in titles:
                checked_title(title,expected)
            rows = counters(folder)
            if not rows:
                raise ValueError("no machine-code observations")
            save(folder/"return.json", dict(page=page,fixture=hashlib.sha256(original).hexdigest(),
                 milestones=milestones,final=rows,measurement=measured))
        finally:
            finished.set()
            server.shutdown()


if __name__ == "__main__":
    if os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
        raise RuntimeError("GitHub VM only")
    out = Path("counts")
    out.mkdir()
    exe = Path("app/sanderling").resolve()
    for name, sha in PREVIEW33_INPUTS["resources"].items():
        if hashlib.sha256((exe.parent/name).read_bytes()).hexdigest() != sha:
            raise ValueError(name)
    save(out/"host.json", dict(run=os.environ["GITHUB_RUN_ID"],source=os.environ["GITHUB_SHA"],
         binary=hashlib.sha256(exe.read_bytes()).hexdigest()))
    for page in ("pricing","reports"):
        for same_origin in (False, True):
            for trial in range(2):
                site = "same" if same_origin else "different"
                folder = out/f"{page}-{site}-{trial}"
                folder.mkdir()
                visit(exe,folder,page,same_origin)
                print("checked",folder,flush=True)
