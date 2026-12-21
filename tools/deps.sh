#!/usr/bin/env bash
# emuserver is built with forge and frontend beside it: ../forge and ../frontend. This puts them
# there at the commits that deps.txt names, where they are not yet. Selkies is not one of them: the
# session takes it from its own repository at a pinned commit (session/Cargo.toml).
# With --update, it writes the commits that are there now into deps.txt.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ "${1:-}" == --update ]]; then
  {
    for entry in \
      "forge https://github.com/emuforge/forge" \
      "frontend https://github.com/emuforge/frontend"; do
      read -r repo url <<< "$entry"
      [[ -z $(git -C "../$repo" status --porcelain) ]] || { echo "deps: ../$repo has changes that are no commit" >&2; exit 1; }
      echo "$repo $(git -C "../$repo" rev-parse HEAD) $url"
    done
  } > deps.txt.new
  mv deps.txt.new deps.txt
  cat deps.txt
  exit
fi
while read -r repo commit url; do
  [[ -z "$repo" || "$repo" == \#* ]] && continue
  [[ -d "../$repo" ]] && { echo "deps: ../$repo is there"; continue; }
  url=${url:-https://github.com/emuforge/$repo}
  git init -q "../$repo"
  git -C "../$repo" remote add origin "$url"
  git -C "../$repo" fetch -q --depth 1 origin "$commit"
  git -C "../$repo" checkout -q FETCH_HEAD
  echo "deps: $repo $commit"
done < deps.txt
