#!/bin/bash
# Check the x64 Flatpak readout before optionally provisioning its full SDK.
set -euo pipefail
work="$PWD"
app=com.sanderlingbrowser.Sanderling
manifest="$work/base/packaging/catalogs/flatpak"
mkdir -p flatpak-partial/files/lib/sanderling flatpak-partial/files/bin
cp -a extracted/tar/{sanderling,lists} flatpak-partial/files/lib/sanderling/
ln -s ../lib/sanderling/sanderling flatpak-partial/files/bin/sanderling
cp -a extracted/tar/share flatpak-partial/files/
cat > flatpak-partial/metadata <<EOF
[Application]
name=$app
runtime=org.freedesktop.Platform/x86_64/26.08
sdk=org.freedesktop.Sdk/x86_64/26.08
command=sanderling
EOF
flatpak build-finish flatpak-partial
flatpak build-export --arch=x86_64 partial-repo flatpak-partial preview
ostree --repo=partial-repo checkout --user-mode "app/$app/x86_64/preview" partial-checkout
verify() {
  folder="$1"
  echo "44f7b9f54f038fdd0998c0cccb664a4c1ac49f3bb114f5e5938d813193539cf6  $folder/sanderling" | sha256sum -c -
  echo "89cc579e2df2425cc6da7d765515d55cdabf1f23bf6d1cf1dcf0a61f6b2fb081  $folder/lists/compiled-v1.bin" | sha256sum -c -
  # Execute the production deployment check verbatim on the installed result.
  sed -n '/^import hashlib, pathlib, sys$/,/^PY$/p' "$manifest/site.sh" | sed '$d' |
      python3 - "$folder"
}
verify partial-checkout/files/lib/sanderling
echo 'PASS: official flatpak build-export, OSTree checkout, binary/image digests and repository seal check' > results/flatpak-export.txt
mkdir -p flatpak-manifest
cp "$(cat results/flatpak-source-path)" flatpak-manifest/source.tar.xz
python3 - <<'PY'
from pathlib import Path
import hashlib
out=Path("flatpak-manifest")
src=Path("base/packaging/catalogs/flatpak")
app="com.sanderlingbrowser.Sanderling"
with (out/"source.tar.xz").open("rb") as stream:
    digest=hashlib.file_digest(stream,"sha256").hexdigest()
sources="      - type: archive\n        path: source.tar.xz\n        sha256: "+digest+"\n"
for name in (app+".yml",app+".metainfo.xml"):
    value=(src/name).read_text().replace("@SOURCES\n",sources).replace("@VERSION","0.0.0").replace("@DATE","2027-01-02").replace("@NOTES","https://github.com/sanderlingbrowser/sanderling")
    (out/name).write_text(value)
PY
export GNUPGHOME="$RUNNER_TEMP/filter-flatpak-test-key"
mkdir -m 700 "$GNUPGHOME"
gpg --batch --passphrase '' --quick-generate-key "Disposable Sanderling package check" ed25519 sign 1d
if ! timeout 45 flatpak remote-add --user --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo > results/flatpak-prerequisites.log 2>&1 ||
   ! timeout 420 flatpak install --user --noninteractive flathub org.freedesktop.Platform//26.08 org.freedesktop.Sdk//26.08 >> results/flatpak-prerequisites.log 2>&1; then
    echo 'SDK unavailable; see flatpak-prerequisites.log. Partial export checked separately.' > results/flatpak-builder.txt
    exit 0
fi
# The site script builds a temporary signed local repo. Nothing is published.
# The normal host command emits only error codes. Save the composer's detailed
# hints for any host packaging failure while keeping the release manifest intact.
mkdir -p "$work/results/appstream-hints" "$RUNNER_TEMP/appstream-diagnostics"
cat > "$RUNNER_TEMP/appstream-diagnostics/appstreamcli" <<'CLI'
#!/bin/bash
if [[ "$1" == compose ]]; then
    shift
    exec /usr/bin/appstreamcli compose --hints-dir="$APPSTREAM_PROOF_HINTS" "$@"
fi
exec /usr/bin/appstreamcli "$@"
CLI
chmod +x "$RUNNER_TEMP/appstream-diagnostics/appstreamcli"
export APPSTREAM_PROOF_HINTS="$work/results/appstream-hints"
export PATH="$RUNNER_TEMP/appstream-diagnostics:$PATH"
if ! "$manifest/site.sh" "$work/flatpak-manifest" http://127.0.0.1/unpublished "$work/check-site" > results/full-flatpak.log 2>&1; then
    tail -35 results/full-flatpak.log
    exit 1
fi
ostree --repo=check-site/repo checkout --user-mode "app/$app/x86_64/preview" flatpak-final
verify flatpak-final/files/lib/sanderling
echo 'PASS: native x64 module from release manifest, source archive, postprocessing, signed local OSTree repo, installed executable and sidecar' > results/flatpak-builder.txt
