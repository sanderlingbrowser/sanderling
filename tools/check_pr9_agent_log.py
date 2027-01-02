"""Check libtest completion even when browser subprocesses log within test lines."""

import re
import sys
from pathlib import Path


def main():
    receipt, source = map(Path, sys.argv[1:])
    registered = set(re.findall(r"^(\w+): test$", (receipt / "cases.txt").read_text(), re.M))
    declared = set(re.findall(r"#\[test\]\s+fn (\w+)\(", source.read_text()))
    assert registered == declared and len(registered) > 0, (registered ^ declared)
    assert {"javascript_property_and_call_feedback", "native_calls_follow_receiver_and_realm_changes"} <= registered
    log = (receipt / "agent.log").read_text()
    started = re.findall(r"^test (\w+) \.\.\.", log, re.M)
    assert len(started) == len(registered) and set(started) == registered, (started, registered)
    totals = re.findall(
        r"^test result: ok\. (\d+) passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;",
        log, re.M,
    )
    assert totals == [str(len(registered))], totals
    print(f"{len(registered)} source-declared tests started and passed, including both JS tests")


if __name__ == "__main__":
    main()
