#!/usr/bin/env bash
# Builds emuserver's image from its sources, with forge and frontend beside it (../forge and
# ../frontend: tools/deps.sh puts them there, or they are the ones being worked on):
#
#   tools/image.sh IMAGE [label] [--dist]
#
# The build is in the image's own Ubuntu (Dockerfile). The two repositories are handed to it
# without their builds and their history. With --dist, the release's archive is also written to
# dist/. BASE (the linuxserver Ubuntu tag, `resolute` or `arm64v8-resolute`) follows this machine's
# processor unless it is set.
set -euo pipefail
cd "$(dirname "$0")/.."
image=${1:?an image name}
label=${2:-}
dist=false
[[ "${3:-}" == --dist || "${2:-}" == --dist ]] && dist=true
[[ "$label" == --dist ]] && label=
if [[ -z "${BASE:-}" ]]; then
  case $(uname -m) in
    aarch64 | arm64) BASE=arm64v8-resolute ;;
    *) BASE=resolute ;;
  esac
fi

stage=$(mktemp -d)
trap 'rm -rf "${stage:?}"' EXIT
for repo in forge frontend; do
  [[ -d ../$repo ]] || { echo "image: ../$repo is not there (tools/deps.sh)" >&2; exit 1; }
  mkdir -p "$stage/$repo"
  tar -C "../$repo" --exclude=./target --exclude=./.git --exclude='*/target' -cf - . | tar -C "$stage/$repo" -xf -
done

build() {
  docker buildx build \
    --build-context forge="$stage/forge" \
    --build-context frontend="$stage/frontend" \
    --build-arg BASE="$BASE" \
    --build-arg VERSION="$label" \
    "$@" .
}
build --load -t "$image" --build-arg BUILD_DATE="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
if $dist; then
  mkdir -p dist
  build --target dist --output type=local,dest=dist
  ls -l dist/*.tar.gz
fi
