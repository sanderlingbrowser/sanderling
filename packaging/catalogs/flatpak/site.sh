#!/bin/bash
# Makes the folder that people install the Flatpak from: a signed repository with one version, and
# the two files that tell Flatpak about it. Any web server can serve it.
#
#     packaging/catalogs/flatpak/site.sh FILES ADDRESS SITE
#
# FILES is the folder `flatpak` that make.py wrote, and ADDRESS is where SITE will be. GNUPGHOME has
# the secret key, and no other. Needs flatpak-builder, and the runtime and the SDK of the manifest.
set -euo pipefail
app=com.sanderlingbrowser.Sanderling
files=$(cd "$1" && pwd)
address=${2%/}
rm -rf "$3"
mkdir -p "$3"
site=$(cd "$3" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

key=$(gpg --batch --list-secret-keys --with-colons | awk -F: '/^fpr/ { print $10; exit }')
[ -n "$key" ] || { echo "there is no secret key in GNUPGHOME" >&2; exit 1; }
public=$(gpg --batch --export "$key" | base64 -w0)

flatpak-builder --user --force-clean --disable-rofiles-fuse --state-dir="$work/state" \
    --default-branch=preview --repo="$site/repo" --gpg-sign="$key" --subject="Sanderling" \
    "$work/build" "$files/$app.yml"
python3 - "$work/build/files/lib/sanderling" <<'PY'
import hashlib, pathlib, sys
folder = pathlib.Path(sys.argv[1])
image = folder / "lists/compiled-v1.bin"
if image.is_file():
    with image.open("rb") as source, (folder / "sanderling").open("rb") as program:
        expected = b"SanderlingRules1" + hashlib.sha256(source.read(72)).digest()
        program.seek(-len(expected), 2)
        if program.read() != expected:
            sys.exit("Flatpak did not preserve the packaged filter-index seal")
PY
flatpak build-update-repo --title=Sanderling --default-branch=preview --gpg-sign="$key" \
    --generate-static-deltas --prune "$site/repo"

cat > "$site/sanderling.flatpakrepo" <<END
[Flatpak Repo]
Title=Sanderling
Comment=The Sanderling web browser
Homepage=https://sanderlingbrowser.com
Url=$address/repo/
DefaultBranch=preview
GPGKey=$public
END
cat > "$site/sanderling.flatpakref" <<END
[Flatpak Ref]
Name=$app
Branch=preview
Title=Sanderling
IsRuntime=false
Url=$address/repo/
SuggestRemoteName=sanderling
RuntimeRepo=https://dl.flathub.org/repo/flathub.flatpakrepo
GPGKey=$public
END
du -sh "$site"
