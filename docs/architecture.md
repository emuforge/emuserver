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
- Guide / Xbox button (`buttons[16]`), `Select+Start`, and `L3+R3` toggle the menu over a game and `Settings` in the frontend.
- Shared `forge_app::hotkeys::HotkeyTracker` runs live in-game against connected gamepads (`ef_poll_game_hotkeys`), honoring `enable`, `block_delay`, `menu_combo`, `quit_combo`, `guide_opens_menu`, and all 11 chord + keyboard actions (`ef_hotkey_for_key`). Edits made inside `Settings -> Controllers -> Hotkeys & Combos` persist per profile via `GET/PUT /api/hotkeys`.
- Direct pointer/touch forwarding into running cores (`DS` touchscreen, light guns, mice).

## Server Storage (`$EMUSERVER_DATA_DIR`)

| Path | Contents |
|---|---|
| `root_key` | Generated admin root key (`efr_...`, mode `0600`). |
| `emuserver.sqlite` | `sessions`, `profiles`, `api_keys` (hashed secrets, profile, expiry, last use, revocation), `rom_folders`, `saves` (versions, each with the core and build that wrote it), `play_history`, and `kv` (settings per profile). |
| `library.sqlite` | The frontend's own library and metadata, as in the app: what each file is, and what is known of each game. |
| `web-cores/`, `cores/` | Downloaded cores: for browsers, and the native ones that say what a disc is. |
| `pictures/` | Downloaded and resized artwork served via `/api/art/{key}`. |
| `saves/<profile>/<system>-<game>/` | Battery saves and states. A game is known by what is in it, so its saves stay with it when its file is renamed or moved. |

Game files under configured ROM folders are strictly read-only and never modified, moved, or deleted.

## Cores for browsers

The server gets the cores' WebAssembly from the emuforge hub, the first time that a game of theirs is
there, and looks for newer ones once a day. What only a debugger reads is taken out, and they are kept
and sent packed. A core in the folder of own cores is used in place of the hub's, until an admin
chooses a channel.

An admin chooses between the stable release, the nightly build and an own one of each on Settings →
Cores, for everybody on the server. Where a channel has no core for browsers, the other one's is used.

The server asks each core once what it is (its `hello`: buttons and settings), in an interpreter
(`wasmi`) with a limit on what it may do. The pages get it with the list of cores, and make Settings →
Core Settings from it before a game runs.

## What a browser keeps

The address of a core, a picture and a game has its version in it, so a browser keeps it for good and
asks for another address when there is a newer one. The page's own files and its lists are sent packed
with an `ETag`, and are asked about each time. Cartridges are also kept in the browser's Cache API
(`web/cache.js`).

## HTTPS

The same application listens twice: for HTTPS, and for plain HTTP, which is for a reverse proxy and
for development. Keys are made for the address that they were asked for at: the proxy's
(`X-Forwarded-Proto`, `X-Forwarded-Host`), or the request's.

The app asks about a certificate that nobody vouches for, and keeps its SHA-256 with the server's
address (`frontend::server_tls`). It sends nothing, the key neither, before the answer.

Over plain HTTP from another computer a browser has no audio worklet. The page plays sound itself then,
with more delay.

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
| `GET` | `/api/cores` | auth | The cores that play in a browser: sizes, release (`tag`, `channel`), the releases that there are (`stable`, `nightly`), the channel that is `wanted`, and what each says of itself (`hello`). |
| `PUT` | `/api/cores/{id}/channel` | admin | Takes a core from another channel: `{"channel": "stable"}`, `"nightly"`, or `"own"` for the one in the folder of own cores. |
| `POST` | `/api/cores/check` | admin | Looks for newer cores now. |
| `GET` | `/api/cores/coming` | auth | The emulators whose first core the server is still getting: a game of theirs that is started waits for it. |
| `GET` | `/api/cores/{id}` | auth | The core, packed; `?v=` is its version, and that address never changes what it has. |
| `GET` | `/api/games` | auth | Each game's file (`frontend::remote::RemoteGame`): its system, name, size, what it is, and how often this person played it. |
| `GET` | `/api/events` | auth | Server-sent events: `hello` (the number to ask with), `meta` (what the metadata worker says) and `library` (the list of games is a new one). |
| `POST` | `/api/meta/ask?client=N` | auth | Asks the metadata worker, as that number. Only an admin may change or look up anything; the others see what is known. |
| `GET` | `/api/games/{id}/rom` | auth | Read-only ROM bytes with `Range` (`206`), `ETag`, `304`, COOP/COEP headers. |
| `POST` | `/api/plays/{id}` | auth | Increments per-profile play count and timestamp. |
| `GET/POST` | `/api/games/{id}/saves` | auth | A person's saves of a game, each with its device, its date and whether it is in use; or brings one (`kind`, `slot`, `device`, `session`, `core`, `build`, `at`, `use_it`). |
| `GET` | `/api/games/{id}/saves/latest` | auth | The save in use of a `kind` (and of a memory card's `slot`), and what is known of it in the header `x-save`. `204`: there is none. |
| `GET` | `/api/games/{id}/files` | auth | The files that a game is in, its own first: a disc's tracks, a playlist's discs. |
| `GET` | `/api/games/{id}/files/{name}` | auth | A file beside the game, or its own, whole or in parts (`Range`): what a disc's core reads. |
| `GET` | `/api/saves` | auth | All of a person's saves, by game. |
| `GET/DELETE` | `/api/saves/{id}` | auth | A save's bytes; or deletes it. |
| `POST` | `/api/saves/{id}/use` | auth | Every device plays on with this save. |
| `POST` | `/api/library/rescan` | admin | Re-scans read-only folders and computes `frontend::identify` hashes. |
| `GET` | `/api/server/info` | auth | Live server overview, public URL, active profile, folders, profiles, keys, scraper status. |
| `GET/POST` | `/api/server/profiles` | auth/admin | Lists or creates household profiles. |
| `POST` | `/api/server/profiles/switch` | admin | Switches active browser session profile. |
| `DELETE` | `/api/server/profiles/{id}` | admin | Deletes a non-admin profile and revokes its keys (`admin` is protected). |
| `POST/DELETE` | `/api/server/folders` | admin | Adds/removes read-only ROM folders and rescans. |
| `POST` | `/api/server/keys` | admin | Mints scoped/expiring `efk_...` key and returns `pairing_string` + `browser_url`. |
| `DELETE` | `/api/server/keys/{id}` | admin | Revokes an application key. |
| `GET/PUT` | `/api/settings` | auth | Per-profile persisted `settings.txt`. |
| `GET/PUT` | `/api/files` | auth | A person's small files that the app keeps on a disk and a page keeps here: profiles of the cores, controls and layouts, by their names. `PUT` takes those that changed, with `null` for one that is gone. |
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
| Playing | cores as WebAssembly | downloads a cartridge once; reads a disc as it is needed |
| Discs | CHD, and CUE with its files, are streamed; a ZIP is downloaded | the same, and CCI and XISO |
| Changing the disc of a running game | yes | yes |
| Saves: battery, PlayStation card, Xbox saved games | the first two | yes |
| Savestates on the server | yes | yes, but the Xbox's, which stay on the device |
| The list of saves, to take another into use | yes | yes |
| Streamed sessions | no | no |

## The menu over a game

It is the app's (`frontend::game_menu`), in a browser too. The menu only knows a `Control`
(`forge_app::control`), so the page has one that stands for the game in its worker
(`web-ui/src/game.rs`): a session that says what the core's `hello` said (`forge_app::mirror`), and a
list of what the menu did. `app.js` does that: it tells the worker, or the server.

The mapping of controls is the app's as well (`Controls`): the page gives what is held, and gets what
each player holds.

The app keeps profiles, controls and layouts in small files (`forge_app::texts`). In a browser they
are in memory, come from `/api/files` when a person signs in, and go there when they change.

What a browser decides itself, or does not have, is in neither menu: VSync, Show FPS and Rumble.

The browser's Back goes back in here: out of a page of the settings or a menu, from a menu to its
game, and from a game to the library. Only from the library does it leave the page. For that the page
keeps one entry of its own in the history while there is something to go back from.

## How the interface is drawn

With a GPU, the wasm paints nothing: it records a list of what to draw (`forge_app::ui_gpu`), as the
app does, and `web/interface-picture.js` draws the list with WebGL 2 and the app's own shader. The
animations are the app's too. Nothing is drawn while nothing changes.

Without one, the app paints the pixels on the CPU, with no animations. A browser may offer a WebGL that
the CPU runs (llvmpipe, SwiftShader), which costs more than that: the page knows them by their names,
from the same list as the app, and uses WebGL neither for the interface nor for a game's picture then.
When a GPU goes away and does not come back, the CPU goes on.

`?draw=cpu` or `?draw=gpu` in the address chooses by hand.

## The game's picture

The page draws it with the app's own shader (`forge_app::picture`, `web/game-picture.js`), where the app
would have it for the settings Aspect and Integer scaling. The canvas has a dot for each pixel of the
screen, so the browser scales nothing.

## Saves

Of what a game keeps by itself, one save is **in use**: the one that was written last, unless a
person takes another one into use. Every device plays on with it. The others are kept, each with its
device and its date. What is written in one time of play is one save. Savestates are each their own.

The app gets the save in use before a game starts, and brings what it kept after it ended
(`frontend::server_saves`). A save that only the device had goes to the server before another one
takes its place. The ten slots of savestates are the same everywhere: the last state that was saved
in a slot is in it, and one that another device saved there in the meantime is kept beside the
slots. They come and go while the game runs, so that it does not wait for them, and each has its
picture (`PUT /api/saves/{id}/picture`). A PlayStation's memory card is one for all of its games, as the core has it. An
Xbox title's folders go as one `tar`.

## Discs

The app reads a disc's files from the server in blocks of 256 KiB, and some ahead
(`frontend::server_files`). They are kept in the app's cache, of 64 GiB at most, and the games that
were not played for longest make room. A read waits for its block, and so does the game. A core
gets them through `emuforge_files` (`emuforge.h`, interface 0.3). With an older core, the app
downloads the file first.

An arcade set comes with those of the same parent, as a clone's ZIP often has only the chips that
differ. ROMs that are only in a device's or another game's ZIP do not come yet.

In the browser the core runs in a worker, which reads the disc over HTTP in the same blocks
(`FileReader` in `emuforge-wasm.mjs`) and keeps up to 192 MiB of it in memory. The browser's own
cache has the rest for the next time. `GET /api/games/{id}/files` says which files a game is in.

The discs of a game are the files whose names differ only by "Disc 1". The menu over the game puts
another one in: a streamed one at once, a ZIP once it is downloaded. The session is of that disc from
then on, as its savestates are, and the game starts with it the next time.

The server gets the native cores of its discs' systems from the hub, as only they know what a disc
is. `EMUSERVER_CORE_DOWNLOADS=off` turns that off. A disc without its core is known by its first
bytes and its size until there is one.
