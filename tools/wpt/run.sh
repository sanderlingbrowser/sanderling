#!/bin/sh
# Runs web platform tests against the engine. See README.md.
# usage: run.sh WPT-FOLDER RESULT-FOLDER [options of wptrunner] TESTS...
set -eu
here=$(cd "$(dirname "$0")" && pwd)
wpt=$(cd "$1" && pwd)
mkdir -p "$2"
out=$(cd "$2" && pwd)
shift 2
binary=${SANDERLING_WPT:-$here/../../target/release/sanderling-wpt}
cd "$wpt"
export PYTHONPATH="$wpt:$wpt/tools/wptrunner${PYTHONPATH:+:$PYTHONPATH}"
# The runner itself talks to the browser and the servers on this computer.
servers=localhost,127.0.0.1,web-platform.test,not-web-platform.test; export no_proxy=$servers NO_PROXY=$servers
exec python3 "$here/run.py" --product sanderling --binary "$binary" \
    --tests "$wpt" --metadata "$out/metadata" --manifest "$wpt/MANIFEST.json" \
    --no-manifest-update --ssl-type pregenerated --ca-cert-path "$wpt/tools/certs/cacert.pem" --host-key-path "$wpt/tools/certs/web-platform.test.key" --host-cert-path "$wpt/tools/certs/web-platform.test.pem" --processes "${PROCESSES:-4}" --no-fail-on-unexpected --no-restart-on-unexpected \
    --log-wptreport "$out/report.json" --log-raw "$out/raw.log" --log-mach - "$@"
