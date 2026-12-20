#!/usr/bin/env bash
# emuserver is built with forge, frontend, and selkies beside it: ../forge, ../frontend, and
# ../selkies. This puts them there at the commits that deps.txt names, where they are not yet.
# With --update, it writes the commits that are there now into deps.txt.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ "${1:-}" == --update ]]; then
  {
    for entry in \
      "forge https://github.com/emuforge/forge" \
      "frontend https://github.com/emuforge/frontend" \
      "selkies https://github.com/selkies-project/selkies"; do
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
