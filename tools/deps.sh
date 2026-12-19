#!/usr/bin/env bash
# emuserver is built with forge and the frontend beside it: ../forge and ../frontend. This puts them
# there at the commits that deps.txt names, where they are not yet. With --update, it writes the
# commits that are there now into deps.txt.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ "${1:-}" == --update ]]; then
  for repo in forge frontend; do
    [[ -z $(git -C "../$repo" status --porcelain) ]] || { echo "deps: ../$repo has changes that are no commit" >&2; exit 1; }
    echo "$repo $(git -C "../$repo" rev-parse HEAD)"
  done > deps.txt.new
  mv deps.txt.new deps.txt
  cat deps.txt
  exit
fi
while read -r repo commit; do
  [[ -d "../$repo" ]] && { echo "deps: ../$repo is there"; continue; }
  git init -q "../$repo"
  git -C "../$repo" remote add origin "https://github.com/emuforge/$repo"
  git -C "../$repo" fetch -q --depth 1 origin "$commit"
  git -C "../$repo" checkout -q FETCH_HEAD
  echo "deps: $repo $commit"
done < deps.txt
