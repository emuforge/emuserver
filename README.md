# emuserver (POC)

Self-hosted server hosting the **real Rust emuforge `frontend`** compiled to WebAssembly,
serving read-only game folders, `.wasm` emulator cores, and immutable versioned saves.

## Layout

- `server/` - `emuserver` binary (axum + tokio + bundled SQLite).
- `web-ui/` - thin zero-bindgen `cdylib` wrapping `frontend::home::Home` (`DECK`, `KART`, `FOLIO`, `FORGE-01` shells) on CPU `View::draw`.
- `web/` - browser glue (`index.html`, `app.js`, `core-worker.js`, `audio-worklet.js`, `emuforge-wasm.mjs`).

## Run

```sh
EMUSERVER_ROMS_DIR="$HOME/Roms" \
EMUSERVER_DATA_DIR="./data" \
EMUSERVER_CORES_DIR="./cores" \
EMUSERVER_WEB_DIR="./web" \
EMUSERVER_BIND="0.0.0.0:8080" \
./target/release/emuserver
```

On first start, a random root key (`efr_...`) is printed and saved to `./data/root_key` (`0600`).
Open `http://localhost:8080`, enter the root key, and browse/play directly inside the real
emuforge frontend in your browser.
