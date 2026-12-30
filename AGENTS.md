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
- **Verification before committing:**

  ```sh
  node --check web/i18n.js && node --check web/translations.js && node --check web/app.js
  node tools/check-i18n.mjs
  cargo check -p emuserver-web --target wasm32-unknown-unknown
  cargo test -p emuserver
  ```

## Sibling repository pins (`deps.txt`)

- Locally `emuserver` builds against the sibling `../forge` and `../frontend`
  checkouts, while CI runs `tools/deps.sh` and checks out the exact commits
  pinned in `deps.txt`.
- Whenever an `emuserver` change relies on new commits in `../forge` or
  `../frontend` (or ships updated frontend WASM UI), push those sibling repos
  first and run `tools/deps.sh --update` so `deps.txt` pins the new commits in
  the same `emuserver` commit before pushing.
