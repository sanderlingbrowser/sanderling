#!/bin/bash
# Opens a page with film, WebGL, WebAssembly and scripts from each Linux package, and keeps pictures.
#
#     packaging/linux/try.sh PACKAGES FOLDER
#
# PACKAGES is the folder that package.py wrote. FOLDER gets a picture and a log for each package. Fails if a package
# does not start, if something on the page does not work, or if a page is not in the sandbox. Installs the .deb and
# removes Sanderling's data of this user: only for machines that are thrown away afterwards.
set -u
[ "${CI:-}" = true ] || { echo "this installs a package and removes Sanderling's data, so it only runs on a build machine"; exit 2; }
root=$(cd "$(dirname "$0")/../.." && pwd)
packages=$(cd "$1" && pwd)
mkdir -p "$2"
out=$(cd "$2" && pwd)
export SANDERLING_USAGE=0
failed=0
number=0
size=1200x800

open() { # name, command
    number=$((number + 1))
    # Its own address each time, so that nothing is left of the one before.
    local port=$((8200 + number)) screen=":$((80 + number))"
    rm -rf ~/.local/share/sanderling ~/.cache/sanderling "$out/$1.json"
    python3 "$root/packaging/linux/try.py" $port "$out/$1.json" "$root/media/tests/files/index-first.mp4" &
    local server=$!
    Xvfb "$screen" -ac -screen 0 ${size}x24 > /dev/null 2>&1 &
    local display=$!
    sleep 2
    local start=$SECONDS
    DISPLAY=$screen setsid "$2" "http://127.0.0.1:$port/" > "$out/$1.log" 2>&1 &
    local browser=$!
    for _ in $(seq "${TRY_SECONDS:-60}"); do [ -s "$out/$1.json" ] && break; sleep 1; done
    echo "== $1: $((SECONDS - start)) seconds"
    cat "$out/$1.json" 2> /dev/null || { echo "the page never answered"; failed=1; }
    echo
    grep -q '"ok": true' "$out/$1.json" 2> /dev/null || failed=1
    DISPLAY=$screen import -window root "$out/$1.png"
    local held=0
    for process in $(pgrep -f -- content-process); do
        local mode
        mode=$(awk '/^Seccomp:/ { print $2 }' "/proc/$process/status" 2> /dev/null)
        [ "$mode" != 2 ] || held=$((held + 1))
    done
    echo "processes for pages in the sandbox: $held"
    [ $held -gt 0 ] || failed=1
    kill -- -$browser 2> /dev/null
    sleep 3
    grep -vE 'EGL|MESA' "$out/$1.log" | head -20
    cat ~/.local/share/sanderling/crashes.txt 2> /dev/null && failed=1
    kill $server $display
    wait $server $display 2> /dev/null
    return 0
}

sudo apt-get install -y "$packages"/*.deb > "$out/install.txt" 2>&1 || { tail -5 "$out/install.txt"; exit 1; }
open deb /usr/bin/sanderling
chmod +x "$packages"/*.AppImage
[ -e /dev/fuse ] && command -v fusermount3 fusermount > /dev/null || sudo apt-get install -y fuse3 > /dev/null
open appimage "$(ls "$packages"/*.AppImage)"
mkdir -p "$out/unpacked" && tar -xf "$packages"/*-linux-*.tar.xz -C "$out/unpacked" --strip-components 1
open archive "$out/unpacked/sanderling"
rm -rf "$out/unpacked"
rpm -qip --requires "$packages"/*.rpm | grep -E '^(Name|Version|Architecture)|libEGL'

# The .rpm, in the newest Fedora. Its programs come from there, but it shows its window here.
if command -v docker > /dev/null; then
    cat > "$out/fedora" <<'END'
#!/bin/sh
exec docker run --rm --network host --ipc host --security-opt seccomp=unconfined -e DISPLAY -e SANDERLING_USAGE=0 \
    -v /tmp/.X11-unix:/tmp/.X11-unix -u someone -e HOME=/home/someone sanderling-fedora sanderling "$@"
END
    chmod +x "$out/fedora"
    cp "$packages"/*.rpm "$out/sanderling.rpm"
    printf 'FROM fedora:latest\nCOPY sanderling.rpm /tmp/\nRUN dnf install -y /tmp/sanderling.rpm && useradd someone\n' \
        | docker build -q -f - "$out" > "$out/install-rpm.txt" 2>&1 \
        && docker tag "$(tail -1 "$out/install-rpm.txt")" sanderling-fedora && open rpm "$out/fedora" \
        || { tail -5 "$out/install-rpm.txt"; echo "the .rpm does not install"; failed=1; }
    rm -f "$out/fedora" "$out/sanderling.rpm"
fi
exit $failed
