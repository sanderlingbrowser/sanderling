#!/bin/sh
# Tries GNOME Keyring as it is after signing in, locked, gone, and without the key. Needs dbus-daemon,
# gnome-keyring and secret-tool. Everything is in a folder of its own.
set -eu
cd "$(dirname "$0")/.."
home=$(mktemp -d)
trap 'rm -rf "$home"' EXIT
test=$(cargo test --test keyring --no-run --message-format short 2>&1 | sed -n 's/.*(\(.*keyring-.*\))/\1/p')
case $test in /*) ;; *) test=$(cd .. && pwd)/$test ;; esac
export HOME="$home" XDG_DATA_HOME="$home/data" XDG_RUNTIME_DIR="$home" KEYRING_FOLDER="$home/profile"
mkdir -p "$KEYRING_FOLDER"
unset DISPLAY WAYLAND_DISPLAY || true
export RUN="'$test' --ignored --nocapture 2>/dev/null | sed -n 's/.*RESULT //p'"
unlocked() { dbus-run-session -- sh -c "printf pw | gnome-keyring-daemon --unlock --components=secrets >/dev/null 2>&1; $1"; }
echo "no bus:";                 DBUS_SESSION_BUS_ADDRESS=unix:path=/nowhere sh -c "$RUN"
echo "new key:";                unlocked "$RUN"
echo "the next time:";          unlocked "$RUN"
echo "no bus, with a key:";     DBUS_SESSION_BUS_ADDRESS=unix:path=/nowhere sh -c "$RUN"
echo "locked, nobody answers:"; timeout 400 dbus-run-session -- sh -c "gnome-keyring-daemon --start --components=secrets >/dev/null 2>&1; $RUN"
echo "again:";                  unlocked "$RUN"
echo "key deleted:";            unlocked "secret-tool clear application sanderling; $RUN"
