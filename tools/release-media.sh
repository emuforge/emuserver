#!/usr/bin/env bash
# Makes what emuforge.org shows of a release, from the release's own package:
#
#   tools/release-media.sh emuserver-x86_64-linux.tar.gz OUT
#
# writes OUT/emuserver-showcase.tar.gz (the pictures) and OUT/emuserver-demo.tar.gz (the demo), and plays
# the demo in a browser. The emulators and the app are those of their newest stable releases. It needs ../homebrew,
# Python with Pillow and Playwright (with its Chromium), Xvfb, ImageMagick, openssl and certutil.
set -euo pipefail
package=$(realpath "$1")
mkdir -p "$2"
out=$(realpath "$2")
cd "$(dirname "$0")/.."
work=$(mktemp -d)
trap 'rm -rf "${work:?}"' EXIT
tar -xzf "$package" -C "$work"
mkdir "$work/cores"
for id in nesemu snesemu mdemu gbemu gbaemu msemu; do
  curl -fsSL --proto '=https' --retry 5 -o "$work/core.zip" \
    "https://github.com/emuforge/$id/releases/latest/download/$id-wasm32.zip"
  unzip -q -o -j "$work/core.zip" "$id.wasm" -d "$work/cores"
done
curl -fsSL --proto '=https' --retry 5 -o "$work/app.tar.gz" \
  https://github.com/emuforge/frontend/releases/latest/download/emuforge-x86_64-linux-glibc.tar.gz
mkdir "$work/app"
tar -xzf "$work/app.tar.gz" -C "$work/app"
app=$(find "$work/app" -type f -name emuforge | head -1)
from=(--server "$work/emuserver/emuserver" --web "$work/emuserver/web" --cores "$work/cores")
tools/demo.py "${from[@]}" --out "$work/demo" --tarball "$out/emuserver-demo.tar.gz"
tools/demo-check.py "$work/demo"
# A runner has no GPU.
tools/capture-showcase.py "${from[@]}" --software --app "$app" --out "$work/showcase" --tarball "$out/emuserver-showcase.tar.gz"
ls -l "$out"
