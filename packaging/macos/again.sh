#!/bin/bash
# Repeats the tests that failed in a run of `cargo test`, each by itself and up to three times.
#
#     packaging/macos/again.sh REPORT
#
# Only for GitHub's Macs with Intel processors. They draw without a graphics card and wake programs up
# to a tenth of a second late, so each run has others that do not get done in time. What is really
# broken fails each time. What ended by a signal is a crash, and is not tried again. Says which ones
# needed it. The exit code says whether each passed in the end.
set -uo pipefail
code=0
if grep -q "process didn't exit successfully.*(signal: " "$1"; then
    echo "AGAIN: something crashed, so nothing is repeated"
    exit 1
fi
found=$(sed -nE 's/^error: test failed, to rerun pass `(.*)`$/\1/p' "$1" | sort -u)
[ -n "$found" ] || { echo "AGAIN: no failed test found, so something else is wrong"; exit 1; }
rows=$(awk '
    { sub(/\r$/, "") }
    /^ *Running / { n = 0 }
    / \.\.\. FAILED$/ || (/^test / && / \.\.\. FAILED/) { sub(/.*(^|[^a-z])test /, ""); sub(/ \.\.\. .*/, ""); names[n++] = $0 }
    /^error: test failed, to rerun pass `/ { sub(/^[^`]*`/, ""); sub(/`$/, ""); for (i = 0; i < n; i++) print $0 "\t" names[i]; if (!n) print $0 "\t"; n = 0 }
' "$1")
while IFS=$'\t' read -r which name; do
    for round in 1 2 3; do
        # shellcheck disable=SC2086
        cargo test --release --locked $which -- ${name:+--exact "$name"} < /dev/null > again.txt 2>&1 \
            && { [ -z "$name" ] || grep -q '^test result: ok. 1 passed' again.txt; } \
            && { echo "AGAIN: $which $name passed in round $round"; continue 2; }
        grep -A60 '^running' again.txt
        ! grep -q "process didn't exit successfully.*(signal: " again.txt || break
    done
    echo "AGAIN: $which $name FAILED each time"
    code=1
done <<< "$rows"
exit $code
