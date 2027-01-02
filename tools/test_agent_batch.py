"""Exercise the batch reader against a local MCP stand-in."""
import os
from pathlib import Path
import tempfile
import unittest

from agent_batch import read_batch

FAKE = """#!/usr/bin/env python3
import json
import sys

assert sys.argv[1:] == ["--mcp"]
for index, line in enumerate(sys.stdin, 1):
    req = json.loads(line)
    assert req["method"] == "tools/call"
    assert req["params"]["name"] == "open"
    url = req["params"]["arguments"]["url"]
    content = [{"type": "text", "text": str(index) + " " + url}]
    result = {"isError": url.endswith("fail"), "content": content}
    print(json.dumps({"id": req["id"], "result": result}), flush=True)
"""


class TestBatch(unittest.TestCase):
    def test_rejects_invalid_batch_before_launch(self):
        for pages in ([], ["file:///tmp"], ["https://name@example.org"],
                      ["https://a.test", "https://b.test"], ["http://example.org"] * 33):
            with self.assertRaises(ValueError):
                read_batch("nonexistent", pages)

    @unittest.skipUnless(os.name == "posix", "stand-in needs a shebang")
    def test_reuse_and_failure(self):
        with tempfile.TemporaryDirectory() as folder:
            binary = Path(folder) / "fake"
            binary.write_text(FAKE)
            binary.chmod(0o700)
            a, b = "https://a.test/one", "https://a.test/two"
            self.assertEqual(read_batch(binary, [a, b]), ["1 " + a, "2 " + b])
            self.assertEqual(read_batch(binary, [b]), ["1 " + b])
            with self.assertRaises(RuntimeError):
                read_batch(binary, [a, "https://a.test/fail"])


if __name__ == "__main__":
    unittest.main()
