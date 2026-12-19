# emuserver

Self-hosted Rust server hosting the **real Rust emuforge `frontend`** compiled to WebAssembly
as a single pane of glass in the browser, serving read-only game folders, `.wasm` emulator cores,
server-side metadata scraping, household profiles, QR device pairing, and immutable versioned saves.

## Layout

- `server/` - `emuserver` binary (`axum` + `tokio` + bundled `rusqlite` + `frontend::meta::Meta` + `frontend::identify`).
- `web-ui/` - thin zero-bindgen `cdylib` (`emuserver_web.wasm`) wrapping the full `frontend::front::Front` (`DECK`, `KART`, `FOLIO`, `FORGE-01` shells, `Settings`, `Server` admin, pure-Rust `QR` pairing modal, themed `LoadingView`, and in-canvas `PauseMenu`).
- `web/` - browser host (`index.html`, `app.js`, `cache.js`, `core-worker.js`, `audio-worklet.js`, `emuforge-wasm.mjs`).
- `docs/` - architecture, storage schema, API reference, and next-phase roadmap.

## Run

```sh
EMUSERVER_ROMS_DIR="$HOME/Roms" \
EMUSERVER_DATA_DIR="./data" \
EMUSERVER_CORES_DIR="./cores" \
EMUSERVER_WEB_DIR="./web" \
EMUSERVER_BIND="0.0.0.0:8080" \
./target/release/emuserver
```

Optional environment variables:
- `EMUSERVER_PUBLIC_URL` - explicit origin embedded in QR pairing codes (e.g. `https://emu.home.lan`). Defaults to `X-Forwarded-Proto` + `Host`.
- `EMUSERVER_CORE_DOWNLOADS` - `off`: the native cores that say what a disc is are not downloaded.

On first start, a random root key (`efr_...`) is printed and saved to `./data/root_key` (`0600`).
Open `http://localhost:8080`, enter the root key (or a scoped `efk_...` / `efk_...@host` pairing key),
and browse, configure, pair devices, and play directly inside the emuforge frontend.

## Build

```sh
cargo build -p emuserver --release
cargo build -p emuserver-web --target wasm32-unknown-unknown --release
cp target/wasm32-unknown-unknown/release/emuserver_web.wasm web/emuserver_web.wasm
```

See [docs/architecture.md](docs/architecture.md) for the full storage layout, API surface, client caching, and roadmap.

## Test

```sh
cargo test -p emuserver                       # the server over HTTP, and the app's screen against it
python3 tools/browser-check.py --roms FOLDER  # the page in Chromium (needs Playwright for Python)
```

`browser-check.py` starts a server of its own with a temporary data folder. It only reads the
folder of games, and looks nothing up online. The frontend's own tests need the forge next to it:
`cargo test --lib --config 'patch."https://github.com/emuforge/forge".forge-app.path="../forge/crates/forge-app"'`,
with a `patch` for each forge crate of its `Cargo.toml`.
