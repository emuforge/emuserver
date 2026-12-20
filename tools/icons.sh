#!/bin/bash
# Makes the page's icons (web/icons/) from emuserver's logo. They are in this repository, so
# this is only needed when the logo changes. It needs rsvg-convert.
set -euo pipefail
cd "$(dirname "$0")/.."
logo=assets/logo/emuserver-icon.svg
mkdir -p web/icons
cp "$logo" web/icons/emuserver.svg
draw() { rsvg-convert -w "$1" -h "$1" -o "web/icons/$2.png"; }
draw 192 emuserver-192 <"$logo"
draw 512 emuserver-512 <"$logo"
# A phone cuts these to its own shape: the background goes to the edge, and the logo stays inside.
whole=$(sed -e 's|<rect x="5"[^>]*/>|<rect width="120" height="120" fill="#101216"/><g transform="translate(7.2 7.2) scale(.88)">|' -e 's|</svg>|</g></svg>|' "$logo")
draw 192 maskable-192 <<<"$whole"
draw 512 maskable-512 <<<"$whole"
draw 180 apple-touch-180 <<<"$whole"
