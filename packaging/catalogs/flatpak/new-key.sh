#!/bin/bash
# Makes the key that signs our Flatpak repository. Once, and never again: everybody who installs the
# Flatpak trusts this key for good. Run it on a computer of the person who releases.
#
#     bash new-key.sh FOLDER
#
# FOLDER gets key.gpg, the public half, which belongs into the repository sanderlingbrowser/flatpak.
# The secret half only goes into the clipboard, for the secret FLATPAK_KEY of its environment and for
# a password manager. Nothing here shows it or writes it to a disk.
set -euo pipefail
if command -v clip.exe > /dev/null; then copy=(clip.exe)
elif command -v wl-copy > /dev/null; then copy=(wl-copy)
elif command -v xclip > /dev/null; then copy=(xclip -selection clipboard)
else echo "there is no program for the clipboard (clip.exe, wl-copy or xclip)" >&2; exit 1
fi
[ -d "$1" ] || { echo "there is no folder $1" >&2; exit 1; }
[ ! -e "$1/key.gpg" ] || { echo "$1/key.gpg is there already" >&2; exit 1; }
[ -d /dev/shm ] || { echo "there is no folder in memory, /dev/shm" >&2; exit 1; }
GNUPGHOME=$(mktemp -d -p /dev/shm)
export GNUPGHOME
trap 'gpgconf --kill gpg-agent; rm -rf "$GNUPGHOME"' EXIT
gpg --batch --quiet --passphrase '' --quick-generate-key 'Sanderling Flatpak <social@sanderlingbrowser.com>' rsa4096 sign never
gpg --batch --export-secret-keys | base64 -w0 | "${copy[@]}"
gpg --batch --export > "$1/key.gpg"
echo "The secret half is in the clipboard. Paste it into your password manager and into the page"
echo "https://github.com/sanderlingbrowser/flatpak/settings/environments (github-pages, Add environment secret) as FLATPAK_KEY."
read -rp "Press Enter when both are saved. This empties the clipboard. " < /dev/tty
printf ' ' | "${copy[@]}"
