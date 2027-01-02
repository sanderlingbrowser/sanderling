"""Starts the runner of the web platform tests with the same setup as `wpt run`, for a product that
`wpt run` does not know."""

import argparse
import os
import sys

from tools import localpaths  # noqa: F401
from wptrunner import wptrunner

if __name__ == "__main__":
    parser = argparse.ArgumentParser(add_help=False)
    parser.add_argument("--metadata")
    os.makedirs(parser.parse_known_args()[0].metadata, exist_ok=True)
    sys.exit(wptrunner.main())
