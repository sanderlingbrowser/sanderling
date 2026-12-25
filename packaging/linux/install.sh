#!/bin/sh
# Adds Sanderling to the menu of the desktop for one user, or removes it with --remove.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
base="${XDG_DATA_HOME:-$HOME/.local/share}"
program="$HOME/.local/opt/sanderling"
command="$HOME/.local/bin/sanderling"
entry="$base/applications/sanderling.desktop"
icons="$base/icons/hicolor"

refresh() {
    if command -v update-desktop-database > /dev/null; then
        update-desktop-database "$base/applications" || true
    fi
    # Desktops look for new icons when the time of this folder changes.
    if [ -d "$icons" ]; then touch "$icons"; fi
}

case "${1:-}" in
--remove)
    rm -rf "$program"
    rm -f "$command" "$entry" "$icons"/*/apps/sanderling.png "$icons"/scalable/apps/sanderling.svg
    refresh
    echo "Sanderling is removed. Your bookmarks and settings are still in $base/sanderling."
    ;;
"")
    if [ "$here" = "$program" ]; then
        echo "Run this from the folder that you unpacked." >&2
        exit 1
    fi
    mkdir -p "$program" "$HOME/.local/bin" "$base/applications" "$icons"
    # The program may be running, so it is replaced and not written over. Extensions that were
    # added to the old folder stay.
    rm -f "$program/sanderling"
    cp -R "$here/." "$program/"
    ln -sf "$program/sanderling" "$command"
    cp -R "$here/share/icons/hicolor/." "$icons/"
    # A desktop may not look for programs in ~/.local/bin.
    sed "s|^Exec=sanderling|Exec=\"$program/sanderling\"|" \
        "$here/share/applications/sanderling.desktop" > "$entry"
    refresh
    echo "Sanderling is in the menu of your desktop now. This folder is no longer needed."
    ;;
*)
    echo "usage: install.sh [--remove]" >&2
    exit 1
    ;;
esac
