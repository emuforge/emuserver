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
| `emuserver.sqlite` | `sessions`, `profiles`, `api_keys` (hashed secrets, profile, expiry, last use, revocation), `rom_folders`, `saves` (versions, each with the core and build that wrote it), `play_history`, and `kv` (settings per profile). |
| `library.sqlite` | The frontend's own library and metadata, as in the app: what each file is, and what is known of each game. |
| `pictures/` | Downloaded and resized artwork served via `/api/art/{key}`. |
| `saves/<profile>/<system>-<game>/` | Battery saves and states. A game is known by what is in it, so its saves stay with it when its file is renamed or moved. |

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
| `GET` | `/api/games` | auth | Each game's file (`frontend::remote::RemoteGame`): its system, name, size, what it is, and how often this person played it. |
| `GET` | `/api/events` | auth | Server-sent events: `hello` (the number to ask with), `meta` (what the metadata worker says) and `library` (the list of games is a new one). |
| `POST` | `/api/meta/ask?client=N` | auth | Asks the metadata worker, as that number. Only an admin may change or look up anything; the others see what is known. |
| `GET` | `/api/games/{id}/rom` | auth | Read-only ROM bytes with `Range` (`206`), `ETag`, `304`, COOP/COEP headers. |
| `POST` | `/api/plays/{id}` | auth | Increments per-profile play count and timestamp. |
| `GET/POST` | `/api/games/{id}/saves` | auth | Lists or creates immutable save versions (`kind=battery|state|memcard`) scoped to profile. |
| `GET` | `/api/games/{id}/saves/latest` | auth | Latest bytes for `kind` (`204 No Content` if none exists yet). |
| `GET/DELETE` | `/api/games/{id}/saves/{vid}` | auth | Fetches or deletes a specific save version belonging to the profile. |
| `POST` | `/api/library/rescan` | admin | Re-scans read-only folders and computes `frontend::identify` hashes. |
| `GET` | `/api/server/info` | auth | Live server overview, public URL, active profile, folders, profiles, keys, scraper status. |
| `GET/POST` | `/api/server/profiles` | auth/admin | Lists or creates household profiles. |
| `POST` | `/api/server/profiles/switch` | admin | Switches active browser session profile. |
| `DELETE` | `/api/server/profiles/{id}` | admin | Deletes a non-admin profile and revokes its keys (`admin` is protected). |
| `POST/DELETE` | `/api/server/folders` | admin | Adds/removes read-only ROM folders and rescans. |
| `POST` | `/api/server/keys` | admin | Mints scoped/expiring `efk_...` key and returns `pairing_string` + `browser_url`. |
| `DELETE` | `/api/server/keys/{id}` | admin | Revokes an application key. |
| `GET/PUT` | `/api/settings` | auth | Per-profile persisted `settings.txt`. |
| `GET/PUT` | `/api/core-settings/{emulator_id}` | auth | Per-profile persisted core settings JSON object, auto-applied on launch. |
| `GET/PUT` | `/api/hotkeys` | auth | Per-profile persisted `hotkeys.txt` (shared with `Settings -> Controllers -> Hotkeys & Combos` and live in-game tracker). |
| `GET` | `/api/art/{*key}` | auth | Serves cached artwork with `ETag`, `304`, and `Cache-Control`. |

## Metadata

There is one metadata worker, the frontend's (`frontend::meta`), and one format for what it is asked
and what it says (`frontend::meta::link`):

- In the app with its own library, the worker is a thread of the app.
- With a server's library, the same questions go to the server as JSON, and the answers come back as
  events. The browser and the app use the same code for it, so every screen works in both.
- A game is named by its system and its id. The server looks it up in its own library, with its own
  hashes. It reads no file that a front end names.
- What changes for everybody (a scan, an edit, a picture) is told to everybody who is connected. What
  one asked for is told to that one.
- A connection that ends is made again, and what is on the screen is asked about again.

## What is there, and what is not yet

| | Browser | App |
|---|---|---|
| Library, search, versions | yes | yes |
| Metadata: cached, scans, search, edits, artwork | yes | yes |
| Pairing | key or link | a pairing key from the clipboard |
| Playing | cores as WebAssembly | downloads the game once, then plays it |
| Games of several files (CUE, M3U) | no | no |
| Saves on the server | battery saves and states | no: they stay on the device |
| Settings -> Saves, with the server's versions | no | no |
| Discs while they are streamed | no | no (`frontend::range_reader` has no user) |
| Streamed sessions | no | no |

A disc without its core installed on the server is known by its first bytes and its size, and by its
own id once there is a core. The server has no native cores yet.
