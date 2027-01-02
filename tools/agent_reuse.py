"""Compare the same nine local MCP reads with and without browser reuse."""
import json
import sys
import threading
import time

from agent_batch import read_batch
from agent_cost import CASES, Handler, ThreadingHTTPServer, cpu, sample


def trial(binary, base, size, pair):
    names = list(CASES) * 3
    urls = [base + name for name in names]
    ready = [CASES[name][1][-1] for name in names]
    observed = []
    output = []
    start = time.monotonic()
    initial = cpu()
    for i in range(0, len(urls), size):
        output.extend(read_batch(binary, urls[i:i + size],
                                 ready=ready[i:i + size], observe=lambda pid: observed.append(sample(pid))))
    elapsed = time.monotonic() - start
    used = cpu() - initial
    correct = 0
    for name, text in zip(names, output):
        expected = CASES[name][1]
        if ("HiddenMarker" not in text and all(m in text for m in expected)
                and not any(m in text for k, (_, markers) in CASES.items()
                            if k != name for m in markers)):
            correct += 1
    row = dict(pair=pair, batch=size, attempts=len(names), correct=correct,
               cpu_s=used, wall_s=elapsed, post_read_pss_kib=[x for x, _ in observed],
               denied=sum(n for _, n in observed))
    print(json.dumps(row), flush=True)
    return correct == len(names) and len(observed) == len(names)


def main(binary):
    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            base = f"http://127.0.0.1:{server.server_port}/"
            passed = True
            for pair in range(6):
                for size in ((1, 3, 9) if pair % 2 == 0 else (9, 3, 1)):
                    passed &= trial(binary, base, size, pair)
            return int(not passed)
        finally:
            server.shutdown()


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1]))
