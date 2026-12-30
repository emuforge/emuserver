#!/usr/bin/env bash
# Builds emuserver for this machine's kind of processor, with its page, and packs it:
#
#   tools/package.sh [label]
#
# writes dist/emuserver-<x86_64|aarch64>-linux.tar.gz, which has a folder emuserver/ with the program
# and web/. The label is the version that it says it is (a release's, or a commit); without one, it is
# Cargo.toml's. It needs Rust with the wasm32-unknown-unknown target; wasm-opt (Binaryen) makes the
# page's program smaller where it is there.
set -euo pipefail
cd "$(dirname "$0")/.."
label=${1:-}
arch=$(uname -m)
target=$(cargo metadata --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')

[[ -n "$label" ]] && export EMUSERVER_BUILD="$label"
export CARGO_PROFILE_RELEASE_LTO=fat CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1 CARGO_PROFILE_RELEASE_STRIP=true
cargo build --release --locked -p emuserver
RUSTFLAGS="-C target-feature=+simd128" CARGO_PROFILE_RELEASE_PANIC=abort \
  cargo build --release --locked -p emuserver-web --target wasm32-unknown-unknown
if [[ -f session/Cargo.toml && "${EMUSERVER_SKIP_SESSION:-0}" != 1 ]]; then
  CARGO_PROFILE_RELEASE_LTO=thin CARGO_PROFILE_RELEASE_CODEGEN_UNITS=4 \
    cargo build --manifest-path session/Cargo.toml --release --locked
fi
# forge-stream: what the page's stream worker runs, the app's own code for a streamed game.
RUSTFLAGS="-C target-feature=+simd128" CARGO_PROFILE_RELEASE_PANIC=abort \
  cargo build --manifest-path ../forge/crates/forge-stream/Cargo.toml --release --lib --target wasm32-unknown-unknown
stream_target=$(cd ../forge && cargo metadata --format-version 1 --no-deps | python3 -c 'import json,sys; print(json.load(sys.stdin)["target_directory"])')

stage=$(mktemp -d)
trap 'rm -rf "${stage:?}"' EXIT
mkdir -p "$stage/emuserver/web" dist
cp "$target/release/emuserver" COPYING README.md "$stage/emuserver/"
if [[ -f session/target/release/emuserver-session ]]; then
  cp session/target/release/emuserver-session "$stage/emuserver/"
fi
cp -r web/icons web/*.js web/*.html web/*.webmanifest ../forge/crates/forge-wasm/js/emuforge-wasm.mjs ../forge/crates/forge-wasm/js/emuforge-gpu.mjs "$stage/emuserver/web/"
cp "$stream_target/wasm32-unknown-unknown/release/forge_stream.wasm" "$stage/emuserver/web/"
page="$target/wasm32-unknown-unknown/release/emuserver_web.wasm"
if command -v wasm-opt > /dev/null; then
  wasm-opt -O3 --enable-simd --enable-bulk-memory --enable-sign-ext --enable-mutable-globals \
    --enable-nontrapping-float-to-int "$page" -o "$stage/emuserver/web/emuserver_web.wasm"
else
  cp "$page" "$stage/emuserver/web/"
fi
tar -C "$stage" --owner=0 --group=0 --sort=name -czf "dist/emuserver-$arch-linux.tar.gz" emuserver
ls -l "dist/emuserver-$arch-linux.tar.gz"
