#!/usr/bin/env bash
# Runs local and CI prechecks for emuforge/emuserver and stops at the first failure.
# Run it before every commit or push:
#
#   tools/check.sh
#
# With names, runs only those parts:
#   tools/check.sh deps scripts i18n tests wasm session
#
# Cargo checks run with `--locked` against the exact sibling commits pinned in deps.txt
# (staging temporary checkouts when local ../forge or ../frontend are on different commits
# or dirty), matching what CI runs after tools/deps.sh.
set -euo pipefail
cd "$(dirname "$0")/.."
repo_root=$PWD

step() { echo "check: $*" >&2; "$@"; }

stage_dir=""
work_dir=""
cleanup() {
  if [[ -n "$stage_dir" && -d "$stage_dir" ]]; then
    rm -rf "$stage_dir"
  fi
}
trap cleanup EXIT

# Ensures `work_dir` points at an emuserver tree whose sibling ../forge and ../frontend
# match the exact commits pinned in deps.txt (so --locked checks match CI identically).
ensure_work_dir() {
  if [[ -n "$work_dir" ]]; then
    return 0
  fi

  local need_stage=0
  local repo commit head
  while read -r repo commit _; do
    [[ -z "$repo" || "$repo" == \#* ]] && continue
    if [[ ! -d "../$repo" ]]; then
      echo "check: missing sibling ../$repo (run tools/deps.sh first)" >&2
      return 1
    fi
    if git -C "../$repo" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
      head=$(git -C "../$repo" rev-parse HEAD)
      if [[ "$head" != "$commit" ]] || [[ -n "$(git -C "../$repo" status --porcelain)" ]]; then
        need_stage=1
      fi
    fi
  done < deps.txt

  if ((need_stage == 0)); then
    work_dir=$repo_root
    return 0
  fi

  stage_dir=$(mktemp -d)
  while read -r repo commit _; do
    [[ -z "$repo" || "$repo" == \#* ]] && continue
    if ! git -C "../$repo" cat-file -e "${commit}^{commit}" 2>/dev/null; then
      echo "check: ../$repo does not have commit $commit pinned in deps.txt (run git -C ../$repo fetch)" >&2
      return 1
    fi
    head=$(git -C "../$repo" rev-parse --short HEAD)
    echo "check: staging ../$repo at deps.txt pin ${commit:0:7} (local checkout is $head)" >&2
    mkdir -p "$stage_dir/$repo"
    git -C "../$repo" archive "$commit" | tar -C "$stage_dir/$repo" -xf -
  done < deps.txt

  mkdir -p "$stage_dir/emuserver"
  tar -C "$repo_root" \
    --exclude=./.git \
    --exclude=./target \
    --exclude=./session/target \
    --exclude=./dist \
    -cf - . | tar -C "$stage_dir/emuserver" -xf -
  work_dir="$stage_dir/emuserver"
}

deps() {
  local repo commit
  while read -r repo commit _; do
    [[ -z "$repo" || "$repo" == \#* ]] && continue
    if [[ ! -d "../$repo" ]]; then
      echo "check: missing sibling ../$repo (run tools/deps.sh first)" >&2
      return 1
    fi
    if git -C "../$repo" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
      if ! git -C "../$repo" cat-file -e "${commit}^{commit}" 2>/dev/null; then
        echo "check: ../$repo does not contain commit $commit pinned in deps.txt" >&2
        return 1
      fi
      if git -C "../$repo" rev-parse --verify --quiet origin/main >/dev/null 2>&1; then
        if ! git -C "../$repo" merge-base --is-ancestor "$commit" origin/main 2>/dev/null; then
          echo "check: deps.txt pins $repo $commit, which is not on origin/main (push ../$repo first)" >&2
          return 1
        fi
      fi
    fi
  done < deps.txt
  echo "check: deps.txt pins verified" >&2
}

scripts() {
  step shellcheck tools/*.sh
  echo "check: find root -name run -exec shellcheck {} +" >&2
  find root -name run -exec shellcheck {} +
  local file
  for file in web/*.js; do
    step node --check "$file"
  done
}

i18n() {
  step node tools/check-i18n.mjs
}

tests() {
  ensure_work_dir
  echo "check: cargo test --locked -p emuserver" >&2
  (cd "$work_dir" && CARGO_TARGET_DIR="$repo_root/target" cargo test --locked -p emuserver)
}

wasm() {
  if ! rustup target list --installed | grep -qx 'wasm32-unknown-unknown'; then
    if [[ ${explicit_wasm:-0} == 1 || ${EMUFORGE_REQUIRE_ALL:-0} == 1 ]]; then
      echo "check: rustup target wasm32-unknown-unknown is not installed" >&2
      return 1
    fi
    echo "check: skipping wasm (wasm32-unknown-unknown target not installed)" >&2
    return 0
  fi
  ensure_work_dir
  echo "check: cargo check --locked -p emuserver-web --target wasm32-unknown-unknown" >&2
  (cd "$work_dir" && CARGO_TARGET_DIR="$repo_root/target" \
    cargo check --locked -p emuserver-web --target wasm32-unknown-unknown)
  echo "check: cargo check --manifest-path ../forge/crates/forge-stream/Cargo.toml --lib --target wasm32-unknown-unknown" >&2
  (cd "$work_dir" && CARGO_TARGET_DIR="$repo_root/target" \
    cargo check --manifest-path ../forge/crates/forge-stream/Cargo.toml --lib --target wasm32-unknown-unknown)
}

session() {
  ensure_work_dir
  echo "check: cargo test --manifest-path session/Cargo.toml --locked" >&2
  (cd "$work_dir" && CARGO_TARGET_DIR="$repo_root/session/target" \
    cargo test --manifest-path session/Cargo.toml --locked)
}

parts=(deps scripts i18n tests wasm session)
explicit_wasm=0
if (($# == 0)); then
  set -- "${parts[@]}"
else
  for part in "$@"; do
    [[ $part == wasm ]] && explicit_wasm=1
  done
fi
for part in "$@"; do
  [[ " ${parts[*]} " == *" $part "* ]] || {
    echo "check: '$part' is not one of: ${parts[*]}" >&2
    exit 2
  }
done
for part in "$@"; do "$part"; done
echo "check: all passed ($*)" >&2
