#!/bin/bash
# Describes the newest public version with make.py: latest.sh OUTPUT. Prints its version. Needs GH_TOKEN.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
release=$(gh api repos/sanderlingbrowser/sanderling/releases/latest --jq '.tag_name + " " + .published_at[:10]')
read -r tag date <<< "$release"
sums=$(mktemp)
curl -sSfLo "$sums" "https://github.com/sanderlingbrowser/sanderling/releases/download/$tag/SHA256SUMS.txt"
python3 "$here/make.py" "${tag#v}" "$date" "$sums" "$1" >&2
echo "${tag#v}"
