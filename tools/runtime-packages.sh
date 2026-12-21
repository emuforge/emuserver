#!/usr/bin/env bash
# The Ubuntu packages that the programs in FOLDER need when they run, one a line, as this system
# (the image's build) has them: the libraries they link, and those Selkies opens by name when it
# runs (its encoders', the sound's and the GPU's). The image installs them, so what it has is
# what the programs were built against, whatever the release calls its packages.
#
#   tools/runtime-packages.sh FOLDER
set -euo pipefail
folder=$1

libs() {
  for program in "$folder/emuserver" "$folder/emuserver-session"; do
    [[ -f $program ]] && ldd "$program" | awk '/=> \// { print $3 }'
  done
  for name in libva.so libva-drm.so libEGL.so libgbm.so libdrm.so libvulkan.so libpulse.so \
    libopus.so libx264.so libx265.so libvpx.so libSvtAv1Enc.so libdav1d.so libde265.so; do
    ldconfig -p | awk -v name="$name" 'index($1, name) == 1 { print $NF }'
  done
}

libs | sort -u | while read -r lib; do
  dpkg -S "$(readlink -f "$lib")" 2>/dev/null || dpkg -S "$lib" 2>/dev/null || true
done | cut -d: -f1 | grep -v -- '-dev$' | sort -u
