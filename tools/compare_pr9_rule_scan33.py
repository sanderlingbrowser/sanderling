"""Build a differential check from the shipped sources and time both classifiers."""
from pathlib import Path
import os
import subprocess


def module(name):
    base = Path(name) / "src/ad_block"
    text = (base / "filters.rs").read_text()
    functions = text[text.index("fn hiding_filter("):text.index("/// Parts of about the same size")]
    start, = [s for s in (base / "page_script.rs").read_text().splitlines() if "const START:" in s]
    return f"mod {name} {{ use super::HidingFilter; {start}\n pub {functions} }}"


if os.getenv("RUNNER_ENVIRONMENT") != "github-hosted":
    raise SystemExit("Use the hosted VM for this comparison.")
probe = Path(__file__).with_name("pr9_rule_scan33.rs").read_text()
Path("scan.rs").write_text(probe+"\n"+module("stock")+"\n"+module("candidate"))
subprocess.run(["rustc", "--edition", "2024", "-O", "scan.rs"], check=True)
subprocess.run(["./scan", "stock/lists/easylist.txt", "stock/lists/easyprivacy.txt", "stock/src/ad_block/own.txt"], check=True)
