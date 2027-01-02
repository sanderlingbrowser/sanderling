#!/bin/bash
# Opens pages in the app as people get it: signed by us and checked by Apple, with its pages in the
# sandbox. Only for build machines, see try.sh.
code=0 start=$(date '+%Y-%m-%d %H:%M:%S')
codesign --display --verbose=2 target/package/macos/Sanderling.app 2>&1 | grep -E '^Authority|flags'
CI=true packaging/macos/try.sh report/signed-pages || code=1
# Only a page in the sandbox is refused anything.
log show --start "$start" --style compact --predicate 'sender == "Sandbox"' > denied.txt
sed -nE 's/.*Sandbox: (sanderling)\([0-9]+\) (deny.*)/\1 \2/p' denied.txt | sort | uniq -c | sort -rn | head -20
grep -q 'Sandbox: sanderling([0-9]*) deny' denied.txt || { echo "the pages do NOT run in the sandbox"; code=1; }
exit $code
