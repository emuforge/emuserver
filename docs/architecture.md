# emuserver Architecture & API

## Single Pane of Glass

All interactive screens are rendered directly by the real Rust `emuforge` `frontend` compiled to
`wasm32-unknown-unknown` (`web-ui/` -> `web/emuserver_web.wasm`). HTML/CSS is limited strictly to
the initial sign-in gate (`#login-overlay`), the full-viewport `#game-canvas` and
`#frontend-canvas`, and transient toast text.

Every browser input is forwarded directly to `Front` and running cores:
- Actual pointer coordinates (`pointermove` / `pointerleave`) via `ef_hover` / `ef_hover_leave` (drives native hit-testing and `cursor: pointer`, with no top-layer overlay boxes painted over artwork or selected items).
- Click, double-click, right-click, touch (`ef_point` + `ef_scroll_end`), drag (`ef_drag`), and vertical/horizontal wheel (`ef_scroll` / `ef_scroll_x`).
- Full keyboard navigation, search (`/` or `Ctrl+F`), and text entry (`ef_typing` / `ef_text`).
- Live connected gamepad snapshots (`ef_pads`) mapped into `forge_app::shell::PadSnapshot` (including L3, R3, Guide/Xbox button, analog sticks, and triggers) for `Settings -> Controllers` and gameplay.
- Guide / Xbox button (`buttons[16]`), `Select+Start`, and `L3+R3` toggle `PauseMenu` in-game and `Settings` in the frontend.
- Shared `forge_app::hotkeys::HotkeyTracker` runs live in-game against connected gamepads (`ef_poll_game_hotkeys`), honoring `enable`, `block_delay`, `menu_combo`, `quit_combo`, `guide_opens_menu`, and all 11 chord + keyboard actions (`ef_hotkey_for_key`). Edits made inside `Settings -> Controllers -> Hotkeys & Combos` persist per profile via `GET/PUT /api/hotkeys`, and `PauseMenu` displays the live shortcut summary.
- Direct pointer/touch forwarding into running cores (`DS` touchscreen, light guns, mice).

## Server Storage (`$EMUSERVER_DATA_DIR`)

| Path | Contents |
|---|---|
| `root_key` | Generated admin root key (`efr_...`, mode `0600`). |
| `emuserver.sqlite` | `sessions`, `profiles`, `api_keys` (SHA-256 hashed secrets, profile scope, expiry, `last_used`, revocation), `rom_folders` (read-only), `games` (includes real `frontend::identify` `meta_id` and `identity_json`), `saves` (immutable versions scoped by `profile_id`), `play_history` (per-profile play counts and timestamps), and `kv` (per-profile `settings.txt`). |
| `library.sqlite` | Real `frontend::meta::Meta` cache (`meta_records`, `meta_matches`, `meta_pictures`, `meta_player`, `meta_requests`, `meta_lists`). |
| `pictures/` | Downloaded and resized artwork served via `/api/art/{key}`. |
| `saves/<profile_id>/<game_id>/` | Immutable battery RAM and save-state binary blobs. |

Game files under configured ROM folders are strictly read-only and never modified, moved, or deleted.

## Client Cache (`web/cache.js`)

The browser host caches downloads in three versioned Cache API buckets:
- `emuserver-cores-v1` - keyed by `/api/cores/{id}?v={size}`
- `emuserver-roms-v1` - keyed by `/api/games/{id}/rom?v={size}-{modified}`
- `emuserver-art-v1` - keyed by `/api/art/{key}`

Paired with HTTP `ETag`, `Cache-Control: private, max-age=604800`, and `304 Not Modified` on the
server, repeat game launches and artwork renders complete immediately without re-downloading.
Inspect or clear caches from the console via `window.__emuserverCache.getCacheStats()` /
`window.__emuserverCache.clearAllCaches()`.

## Auth, Profiles, and QR Pairing

- **Admin root key**: `efr_...` (grants `admin` profile with `is_admin = true`).
- **Application / pairing keys**: sealskin-style `efk_<id>_<secret>` (optionally `@<url>`). Only the SHA-256 hash of `emuserver-key <secret>` is stored on disk. Keys bind to a profile, optional client label, and optional expiry timestamp (`expires_days`).
- **RBAC**: Non-admin profiles can browse, launch games, store/load their own isolated saves and settings, and record play history, while receiving `403 Forbidden` on ROM folders, pairing keys, profile mutations, metadata credentials, and scrapes.
- **QR codes**: Rendered locally on `Canvas` via pure-Rust ISO/IEC 18004 `frontend::qr` (zero external dependencies). Supports both:
  - `efk_<id>_<secret>@<server_url>` (native app pairing)
  - `<server_url>/#key=efk_<id>_<secret>` (browser auto-sign-in via URL fragment, never sent in HTTP access logs)

## HTTP API

| Method | Path | Auth | Notes |
|---|---|---|---|
| `GET` | `/api/me` | public | Returns active session authentication, profile ID/name, and `is_admin`. |
| `POST` | `/api/auth/login` | public | Accepts `efr_...`, `efk_...`, or `efk_...@host`; sets `HttpOnly; SameSite=Strict` cookie. |
| `POST` | `/api/auth/logout` | any | Clears active session. |
| `GET` | `/api/status` | auth | Server version, counts, and ROM roots. |
| `GET` | `/api/cache/manifest` | auth | Storage totals for cores, art, saves, metadata DB, and games. |
| `GET` | `/api/cores` | auth | Available `.wasm` cores and sizes. |
| `GET` | `/api/cores/{id}` | auth | `.wasm` binary with `ETag`, `304`, COOP/COEP headers. |
| `GET` | `/api/games` | auth | Games enriched from `library.sqlite`, sibling `catalog.json`, and per-profile `play_history`. |
| `GET` | `/api/games/{id}/meta` | auth | Full cached `meta_records` JSON rows matching `meta_id`. |
| `GET` | `/api/games/{id}/rom` | auth | Read-only ROM bytes with `Range` (`206`), `ETag`, `304`, COOP/COEP headers. |
| `POST` | `/api/plays/{id}` | auth | Increments per-profile play count and timestamp. |
| `GET/POST` | `/api/games/{id}/saves` | auth | Lists or creates immutable save versions (`kind=battery|state|memcard`) scoped to profile. |
| `GET` | `/api/games/{id}/saves/latest` | auth | Latest bytes for `kind` (`204 No Content` if none exists yet). |
| `GET/DELETE` | `/api/games/{id}/saves/{vid}` | auth | Fetches or deletes a specific save version belonging to the profile. |
| `POST` | `/api/library/rescan` | auth | Re-scans read-only folders and computes `frontend::identify` hashes. |
| `GET` | `/api/server/info` | auth | Live server overview, public URL, active profile, folders, profiles, keys, scraper status. |
| `GET/POST` | `/api/server/profiles` | auth/admin | Lists or creates household profiles. |
| `POST` | `/api/server/profiles/switch` | admin | Switches active browser session profile. |
| `DELETE` | `/api/server/profiles/{id}` | admin | Deletes a non-admin profile and revokes its keys (`admin` is protected). |
| `POST/DELETE` | `/api/server/folders` | admin | Adds/removes read-only ROM folders and rescans. |
| `POST` | `/api/server/keys` | admin | Mints scoped/expiring `efk_...` key and returns `pairing_string` + `browser_url`. |
| `DELETE` | `/api/server/keys/{id}` | admin | Revokes an application key. |
| `POST` | `/api/meta/creds` | admin | Stores IGDB and SteamGridDB credentials. |
| `POST` | `/api/meta/test-igdb` | admin | Tests IGDB credentials via `frontend::meta::Meta`. |
| `POST` | `/api/meta/test-sgdb` | admin | Tests SteamGridDB key via `frontend::meta::Meta`. |
| `POST` | `/api/meta/scrape` | admin | Queues scrape using real `frontend::identify` hashes and configured provider. |
| `GET` | `/api/meta/status` | auth | Live scraper progress and REG-Vault daily call usage. |
| `GET/PUT` | `/api/settings` | auth | Per-profile persisted `settings.txt`. |
| `GET/PUT` | `/api/core-settings/{emulator_id}` | auth | Per-profile persisted core settings JSON object, auto-applied on launch. |
| `GET/PUT` | `/api/hotkeys` | auth | Per-profile persisted `hotkeys.txt` (shared with `Settings -> Controllers -> Hotkeys & Combos` and live in-game tracker). |
| `GET` | `/api/stream/capabilities` | auth | Native-only core availability and `selkies-rtc` codec matrix (`h264`, `vp9`, `av1`, `opus`). |
| `GET/POST` | `/api/stream/sessions` | auth | Lists or creates per-profile remote streaming session leases. |
| `DELETE` | `/api/stream/sessions/{id}` | auth | Closes a streaming session owned by the caller (or any session as admin). |
| `GET` | `/api/art/{*key}` | auth | Serves cached or sibling artwork with `ETag`, `304`, and `Cache-Control`. |

## Progress Across Phases

1. **Native `emuserver` REST client (`frontend::server_client` + `frontend::server_sync`)**: complete and verified end-to-end against live `emuserver` (`server_client_e2e.rs`), with `pair_server_native` (collision-free IDs), background sync populating `Home`, versioned disk cache helpers (`ensure_cached_art`, `ensure_cached_rom` with traversal guards), disk cache stats, and source switching wired into `Front`.
2. **In-canvas modals, Core Settings persistence & Local Cache UI**: complete (`#prompt-overlay` themed modal replaces `window.prompt`; `GET/PUT /api/core-settings/{emulator_id}` auto-applies per-profile core options on launch; `Settings -> Server` auto-refreshes per-bucket cache MB on tab entry and provides `Clear Cache`; `Hotkeys & Combos` reserves banner height so rebinding never shifts rows).
3. **Disc streaming foundation (`frontend::range_reader` + `web/cache.js`)**: complete (`RangeReader<S>` LRU block cache with sequential read-ahead coalescing implementing `Read + Seek`, `HttpRangeSource` verified live against `emuserver` HTTP `206` responses, server-side `MAX_RANGE_CHUNK = 16 MiB` and `bytes=-0` -> `416` hardening, and browser-side `fetchRomBlockCached` backed by Cache API).
4. **Remote streaming session coordinator (`emuserver::stream` + `ServerClient`)**: protocol, typed native REST client methods, and per-profile RBAC lease manager live (both `emuserver` and `selkies` are `MPL-2.0`); next step is attaching the optional `selkies-rtc` + `pixelflux` + `pcmflux` media worker behind a Cargo feature flag.
