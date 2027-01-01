# Architecture

emuserver is three repositories together: this one, the [frontend](https://github.com/emuforge/frontend) (the app) and
[forge](https://github.com/emuforge/forge) (what all of emuforge shares). The emulators come as finished builds.

```text
   your browser                           the emuforge app
  ┌──────────────────────────┐           ┌──────────────────────────┐
  │ the app as WebAssembly   │           │ the app                  │
  │ cores as WebAssembly     │           │ native cores             │
  └────────────┬─────────────┘           └────────────┬─────────────┘
               │  HTTPS: one API for both             │
  ┌────────────┴──────────────────────────────────────┴─────────────┐
  │ emuserver                                                       │
  │   the library    the frontend's own code, over /roms            │
  │   metadata       the frontend's own code, once for everybody    │
  │   saves          versions for each person                       │
  │   cores          fetched, checked, packed, sent                 │
  │   people         profiles, keys, sessions                       │
  └────────────┬───────────────────────────────┬────────────────────┘
               │ only read                     │
        your game folders                   /config
```

The server links the frontend as a library. Which game a file is, how versions belong together, how a name is looked up: that is the same code as in the app, so
both always agree.

## The repository

```text
server/            the program
  src/main.rs        the HTTP API, CLI key subcommand, docs proxy, sending files, starting up
  src/shelf.rs       the library on a thread of its own
  src/live.rs        what everybody is told as it happens (SSE)
  src/saves.rs       saves and savestates
  src/webcores.rs    the cores for browsers: channels, sidecar GPU scripts, downloads, disk reconciliation
  src/access.rs      roles, two-level profile/key permissions, system scoping, kids catalog
  src/admin.rs       folders, profiles, keys
  src/auth.rs        signing in, sessions, secret hashing
  src/accounts.rs    external logins, OIDC and forward-auth endpoints
  src/signin.rs      sign-in settings persistence
  src/oidc.rs        OpenID Connect PKCE client
  src/proxy_auth.rs  forward-auth header self-check
  src/gate.rs        front-door middleware (proxy check, CSRF, bans)
  src/lockout.rs     wrong-key lockouts and IP bans
  src/net.rs         trusted proxies and X-Forwarded-* parsing
  src/web.rs         the page's own files, pre-compressed serving
  src/streams.rs     streamed games: sessions, save staging, native core lookup
  src/wt.rs          shared QUIC/HTTP/3 WebTransport listener, UDP probe, and selkies-wt FEC bridge
  src/rooms.rs       rooms: their links, seats and chat, and each person's sockets to the game
  tests/             the server over HTTP, access boundaries, and the app's client against it
session/           emuserver-session: one streamed game, an emulator and a Selkies stream
  src/main.rs        Selkies WsService, AppEncoderKnobs, and Unix domain socket server
  src/runner.rs      the emulator, DMA-BUF ring + encode thread, scaling/bitrate, live FPS
  src/audio.rs       audio sink, Pace::Own pacing, and 48 kHz resampling for pcmflux
  src/game_ws.rs     the game's socket: buttons, the menu, the size on the screen, encoder knobs
web-ui/            the app as WebAssembly
  src/lib.rs         the functions that a page calls
  src/game.rs        the game in the worker, as the app's menu sees it
  src/overlay.rs     the screen while a game loads
web/               the page
  app.js             what the browser hears, and what the app asks for
  core-worker.js     runs an emulator (with MessageChannel ticks and GPU packet sync)
  i18n.js, translations.js                 16-locale web chrome synced with WASM
  interface-picture.js, game-picture.js    draw with WebGL 2 (or CPU fallback)
  picture-worker.js  unpacks covers and banners
  audio-worklet.js   plays the sound
  cache.js           Cache API ROM cache and IndexedDB local save fallback
  mango-hud.js       stream stats overlay
  room-media.js, room-media-worker.js      co-op webcams and voices
  stream-worker.js   a streamed game: its sockets and WebCodecs, with forge-stream
  stream-client.js   a streamed game as the page sees it
  wt-socket.js       browser WebTransport carrier (QUIC datagrams + control stream)
  wt-repair.js       Reed-Solomon FEC decoder for WebTransport video shards
root/              the container's services
tools/             building, packing, checks, the pictures and the demo
docs/              this documentation
```

From the frontend it uses `library`, `identify` and `games` (what is there), `meta` (looking up), `remote` (the form in which server and app talk about games and
saves) and, for the page, all of the screens. From forge it uses `forge-app` (settings, controls, menus, drawing, and `stream`, the sizes and bitrates of a
stream), `forge-disc` (discs), `forge-wasm` (cores in browsers), `forge-c` (the cores a session runs) and `forge-stream`
(the game's and the room's messages, and the page's stream worker). Streaming is [Selkies](https://selkies.io/): the
session links its `selkies`, `pixelflux` and `pcmflux` crates ([How games stream from the server](streaming.md)).

## What the server keeps

In `/config`, or `EMUSERVER_DATA_DIR`:

| Path | Contents |
|---|---|
| `root_key` | Generated admin server key (`efr_...`, mode `0600`). |
| `emuserver.sqlite` | `sessions`, `profiles` (including virtual-user roles and access policies), `api_keys` (hashed secrets, profile, permissions, expiry, last use, revocation), `kids_games`, `rom_folders`, `saves` (versions, each with the core and build that wrote it), `play_history`, and `kv` (settings and core channels). |
| `library.sqlite` | The frontend's own library and metadata, as in the app: what each file is, and what is known of each game. |
| `web-cores/`, `cores/`, `own-cores/` | Downloaded browser cores (`.wasm` + `<id>-gpu.mjs`), native cores (`lib<id>_libretro.so`) used for disc/arcade identification and server streaming, and admin-supplied local overrides. |
| `cache/<emulator>/` | Persistent shader, JIT (`hot/`), and compiled program (`programs/`) caches shared across streaming sessions. |
| `docs_cache/` | 24-hour cached official emuforge markdown docs served through `/api/docs/{repo}/{path}`. |
| `pictures/` | Downloaded and resized artwork served via `/api/art/{key}`. |
| `saves/<profile>/<system>-<game>/` | Battery saves, memory cards, title save archives, and savestates. A game is known by what is in it, so its saves stay with it when its file is renamed or moved. |
| `tailscale/` | Persistent `tailscaled.state` when built-in Tailscale is enabled. |

Game files under configured ROM folders are strictly read-only and never modified, moved, or deleted.

## From a file to a game on the screen

1. **The shelf** lists the folders. It is a thread with the library's database, and requests read its last list, so nobody waits for a scan.
2. **Each new file is identified.** One with a known title's name is listed as that title at once. Then the contents of every new file are read, and they decide which game it is and whose saves it has. For discs and arcade sets, the server asks the native core of that console.
3. **The core for browsers** is fetched when the first game of its console is there.
4. **Everybody who is connected** hears that the list is a new one, and gets it.
5. **Play:** the page fetches the core and the save in use, opens the game, and the worker runs it. The app does the same with a native core.

## Cores for browsers

The server gets the cores' WebAssembly (and optional `<id>-gpu.mjs` GPU renderer module) from the emuforge hub, the first time that a game of theirs is
there, and looks for newer ones once a day. What only a debugger reads is taken out, and they are kept
and sent packed. A core in the folder of own cores is used in place of the hub's, until an admin
chooses a channel. Cores that require a hardware GPU in the browser (`n64emu`, `dcemu`) are hidden from
local Play when the browser falls back to CPU drawing (`?draw=cpu` or software rendering), while keeping
server streaming available when configured.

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

## Signing in

- **The server key** (`efr_...`) signs in the admin.
- **Profile Keys and App Keys** (`efk_<id>_<secret>`) sign in virtual-user profiles and their devices.
  Creating a profile mints its primary Profile Key (`is_profile_key: true`); profiles with
  `can_issue_keys: true` can mint narrower Level-2 App Keys (`is_profile_key: false`) bounded by
  `intersect(profile_policy, key_permissions)`. The server keeps only the SHA-256 of
  `emuserver-key <secret>`.
- **External accounts** sign in through OpenID Connect or forward-auth headers ([how](signin.md)).
- **Who may do what:** each profile and key carries a role (`admin`, `user`, or `kids`), capability
  flags (`allow_web`, `allow_app`, `allow_stream`, `allow_download`, `allow_multiplayer`,
  `allow_save_sync`), and optional `allowed_systems`. Only admins change folders, cores, profiles,
  and metadata; others get a `403`.
- **QR codes** are made by the frontend (`frontend::qr`): for the app the key with the server's address
  (`efk_<id>_<secret>@<url>`), and for a browser `<url>/#key=efk_<id>_<secret>`, whose last part a
  browser does not send, so that no log has it.

## What the page is told

Every screen is the app's own ([the page is the app](page.md)). It is given what a browser hears:

- The pointer (`ef_hover`, `ef_point`, `ef_drag`, `ef_scroll`), touch gestures (`ef_touch` with DPI-scaled slop, axis-locked vertical/horizontal scroll, elastic overscroll and fling, and 1:1 slider/editor drags), and the keyboard, also for typing (`ef_typing`, `ef_text`).
- Gamepads (`ef_pads`), for the menus, for Settings → Controllers and for games.
- Shortcuts: the app's own (`forge_app::hotkeys`, `ef_poll_game_hotkeys`, `ef_hotkey_for_key`). Each profile has its own, kept by `/api/hotkeys`.
- In a game, the shared per-console multi-touch controller overlay (`ef_game_touch`, `ef_touch_overlay`, with Overlay/Bezel layouts, live Pause Menu editing, and auto-hide when a physical gamepad is used), plus direct pointer/touch forwarding for DS touch screens, light guns and mice.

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

## Saves and discs

[How things stay in sync](sync.md) and [How discs are streamed](discs.md) have these. In the code:

| | App | Browser | Server |
|---|---|---|---|
| Saves | `frontend::server_saves` | `web/app.js` | `server/src/saves.rs` |
| Savestates | `frontend::server_states` | `web-ui/src/game.rs` | the same |
| Discs | `frontend::server_files` | `FileReader` in `emuforge-wasm.mjs` | `send_file` |
| Downloads | `frontend::server_download` | | the same |
| The cache | `frontend::server_sync` | `web/cache.js` | |
| Discs of one game | `frontend::library::discs_of` | the same | `frontend::games::files_of` |

An arcade set comes with those of the same parent, as a clone's ZIP often has only the chips that differ. ROMs that are only in a device's or another game's ZIP do
not come yet.

## What works where

| | Browser | App |
|---|---|---|
| Library, search, versions, 16 UI languages, Settings -> Docs | yes | yes |
| Metadata: cached, scans, search, edits, artwork | yes | yes |
| Pairing / Sign-in | server key, Profile/App Key link, OIDC, or forward-auth | QR code or pairing key |
| Playing | 22 WebAssembly cores (including GPU-accelerated N64 and Dreamcast); 4 native-only consoles (Xbox, PS2, GC, Switch 2) and any other core via **Stream** | all 26 native cores; downloads cartridges once, streams discs on demand |
| Discs | CHD, CUE with its files, Dreamcast `.gdi`/`.cdi`, ISO, and M3U are streamed; a ZIP is downloaded | the same, plus GameCube `.rvz`/`.wia`/`.gcm`/`.ciso`/`.gcz` and Xbox `.cci`/`.xiso` |
| Changing the disc of a running game | PlayStation | PlayStation |
| Saves: battery, PS1/PS2/DC/GC/N64 memory cards, Xbox HDD saves, Switch 2 saves | yes (native via browser cores or server streaming; IndexedDB fallback when Save Sync is off) | yes (local disk fallback when Save Sync is off) |
| Savestates on the server | yes | yes, except large file-backed states (such as Xbox), which stay on the device |
| The list of saves, to take another into use | yes | yes |
