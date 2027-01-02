#!/bin/bash
# Puts together what goes into our two public repositories, homebrew-tap and flatpak:
#
#     packaging/catalogs/repositories/assemble.sh VERSION DATE SHA256SUMS.txt OUTPUT
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$4"
out=$(cd "$4" && pwd)
for name in homebrew-tap flatpak; do
    rm -rf "${out:?}/$name"
    cp -r "$here/$name" "$out/$name"
    mkdir "$out/$name/tools"
    cp -r "$here/latest.sh" "$here/../make.py" "$here/../sanderling.rb" "$here/../flatpak" "$out/$name/tools/"
    rm -f "$out/$name"/tools/flatpak/{try.sh,pages.py}
    cp "$here/../../../LICENSE" "$out/$name/"
    echo out/ > "$out/$name/.gitignore"
done
python3 "$here/../make.py" "$1" "$2" "$3" "$out/made"
mv "$out/made/homebrew/Casks" "$out/homebrew-tap/"
mv "$out/flatpak/index.html" "$out/flatpak/tools/"
rm -rf "$out/made" "$out"/*/tools/__pycache__
