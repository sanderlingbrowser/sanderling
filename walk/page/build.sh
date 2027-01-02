#!/bin/sh
# Makes the two files of src/walk_page that come from Rust. Needs wasm-bindgen 0.2.130.
# The files in the repository come from rustc 1.102.0-nightly (09a4ad6b6 2026-12-16), the one of
# rust-toolchain.toml.
set -e
cd "$(dirname "$0")"
target="${CARGO_TARGET_DIR:-$PWD/target}"
cargo build --locked --release --target wasm32-unknown-unknown
out="$(mktemp -d)"
"${WASM_BINDGEN:-wasm-bindgen}" --target web --no-typescript --out-name walk --out-dir "$out" \
  "$target/wasm32-unknown-unknown/release/walk_page.wasm"
cp "$out/walk.js" ../../src/walk_page/walk.js
gzip -9 -n -c "$out/walk_bg.wasm" > ../../src/walk_page/walk.wasm.gz
rm -r "$out"
