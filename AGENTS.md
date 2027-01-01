# emuforge/emuserver: rules for agents and contributors

Read `harness/AGENTS.md`, `repos/frontend/AGENTS.md`, and `harness/guides/i18n.md`
before changing web chrome, WASM bindings, or server endpoints.

## Internationalization (16 locales, mandatory)

- **Keep web chrome and WASM in sync across all 16 locales** (`en`, `es`, `pt`,
  `fr`, `de`, `it`, `nl`, `pl`, `ru`, `tr`, `vi`, `da`, `ja`, `zh-CN`, `zh-TW`,
  `ko`).
- **Browser hints first, settings override respected:** `web/i18n.js` resolves
  `navigator.languages` / `navigator.language`, sets `<html lang>`, translates
  `web/index.html` (`data-i18n` / `data-i18n-placeholder`) and `web/app.js`
  (`t(...)`), forwards the hint into WASM (`ef_set_locale`) on load and
  `languagechange`, and honors explicit `language = <code>` overrides from
  `settings.txt`.
- **Never add hardcoded English UI strings** to `web/index.html`, `web/app.js`,
  or `web-ui/src/`. Add keys to all 16 locales in `web/translations.js` (or
  `frontend/assets/i18n/*.json` for Rust WASM UI) in the same change.

## Verification before committing or pushing (mandatory)

**Every commit to `emuserver` must pass `tools/check.sh` before committing or
pushing.** Never rely on bare `cargo test` without `--locked`: CI checks out
the exact `forge` and `frontend` commits pinned in `deps.txt` and builds every
target with `--locked`.

```sh
tools/check.sh
```

`tools/check.sh` runs:
- `deps`: verifies every commit pinned in `deps.txt` exists and is already on
  `origin/main` in `../forge` and `../frontend`.
- `scripts`: `shellcheck tools/*.sh`, `find root -name run -exec shellcheck {} +`,
  and `node --check` across every `web/*.js` file.
- `i18n`: `node tools/check-i18n.mjs` (16-locale key and placeholder parity).
- `tests`: `cargo test --locked -p emuserver`.
- `wasm`: `cargo check --locked -p emuserver-web --target wasm32-unknown-unknown`
  and `forge-stream` on `wasm32-unknown-unknown`.
- `session`: `cargo test --manifest-path session/Cargo.toml --locked`.

When local `../forge` or `../frontend` is on a different commit than `deps.txt`
(or has local edits), `tools/check.sh` automatically stages temporary checkouts
at the exact `deps.txt` commits so `--locked` validates what CI will actually
build.

## Sibling repository pins (`deps.txt`) and lockfile hygiene

- Locally `emuserver` builds against the sibling `../forge` and `../frontend`
  checkouts, while CI runs `tools/deps.sh` and checks out the exact commits
  pinned in `deps.txt`.
- **Never commit `Cargo.lock` or `session/Cargo.lock` drift from a newer local
  `../forge` or `../frontend`.** Running `cargo fetch`, `cargo update`, or
  unlocked `cargo build`/`cargo test` while `../forge` or `../frontend` is ahead
  of `deps.txt` silently rewrites dependency edges in `Cargo.lock` /
  `session/Cargo.lock` and breaks `cargo ... --locked` in CI. Always inspect
  lockfile diffs and run `tools/check.sh` before committing.
- Whenever an `emuserver` change intentionally relies on new commits in
  `../forge` or `../frontend` (or ships updated frontend WASM UI), push those
  sibling repos first, run `tools/deps.sh --update` so `deps.txt` pins the new
  pushed commits, and verify with `tools/check.sh` before pushing.
