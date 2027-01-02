#!/bin/bash
# Installs the Flatpak as people do, from a repository with a throwaway key on this machine, updates
# it from OLD to NEW, opens pages, and tries to break out of the sandbox for pages.
#
#     packaging/catalogs/flatpak/try.sh OLD NEW HOLDS REPORT
#
# OLD and NEW are folders `flatpak` that make.py wrote. HOLDS is the test program `holds_linux` of
# the folder sandbox. Needs a display, and Flathub as a remote of this user.
set -euo pipefail
app=com.sanderlingbrowser.Sanderling
here=$(cd "$(dirname "$0")" && pwd)
holds=$(realpath "$3")
mkdir -p "$4"
report=$(cd "$4" && pwd)
work=$(mktemp -d)
for name in right wrong; do
    mkdir -m 700 "$work/$name"
    GNUPGHOME="$work/$name" gpg --batch --quiet --passphrase '' --quick-generate-key "$name" rsa3072 sign 1d
done
export GNUPGHOME="$work/right" SANDERLING_USAGE=0
address=http://127.0.0.1:8765
mkdir "$work/web"
python3 -m http.server 8765 --bind 127.0.0.1 --directory "$work/web" > "$report/server.txt" 2>&1 &
server=$!
trap 'kill $server; flatpak kill $app 2> /dev/null || true' EXIT

echo "== the older version"
"$here/site.sh" "$1" "$address/site" "$work/web/site" > "$report/build-old.txt" 2>&1 || { tail -40 "$report/build-old.txt"; exit 1; }
flatpak install --user --noninteractive --from "$address/site/sanderling.flatpakref"
flatpak info --user "$app" | tee "$report/info-old.txt"

echo "== another key is refused"
GNUPGHOME="$work/wrong" "$here/site.sh" "$2" "$address/site" "$work/web/site" > "$report/build-new.txt" 2>&1 || { tail -40 "$report/build-new.txt"; exit 1; }
before=$(flatpak info --user --show-commit "$app")
flatpak update --user --noninteractive "$app" || true
[ "$(flatpak info --user --show-commit "$app")" = "$before" ] || { echo "IT TOOK A WRONG SIGNATURE"; exit 1; }

echo "== the newer version"
"$here/site.sh" "$2" "$address/site" "$work/web/site" > "$report/build-new.txt" 2>&1 || { tail -40 "$report/build-new.txt"; exit 1; }
tail -1 "$report/build-new.txt"
flatpak update --user --noninteractive "$app"
[ "$(flatpak info --user --show-commit "$app")" != "$before" ] || { echo "no update came"; exit 1; }
flatpak info --user "$app" | tee "$report/info-new.txt"
flatpak info --user --show-permissions "$app"

echo "== the sandbox for pages, inside Flatpak's"
flatpak run --filesystem="$(dirname "$holds")" --command="$holds" "$app" > "$report/holds.txt" 2>&1 || { cat "$report/holds.txt"; exit 1; }
grep -cE '^held' "$report/holds.txt"
tail -1 "$report/holds.txt"

echo "== the folder for downloads, which has another name here"
mkdir -p ~/.config ~/Geladen
echo 'XDG_DOWNLOAD_DIR="$HOME/Geladen"' > ~/.config/user-dirs.dirs
# The browser reads the same file. The second file only looks as if it were in the home folder.
flatpak run --command=sh "$app" -c 'grep DOWNLOAD "$XDG_CONFIG_HOME/user-dirs.dirs" && touch ~/Geladen/file ~/other'
[ -e ~/Geladen/file ] && [ ! -e ~/other ] || { echo "NOT GOOD"; exit 1; }

echo "== pages"
python3 "$here/pages.py" "$app" "$report"
