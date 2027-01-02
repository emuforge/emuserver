# Releases

## 0.2.1

**emuserver leaves alpha.** (Supersedes unpublished `0.2.0` after updating `tools/capture-showcase.py` for the
in-canvas Create App Key modal in CI.) This milestone aligns emuserver across all 26 emuforge emulators (each now
shipping stable releases) and `emuforge` frontend `0.3.0`, adding GPU-accelerated browser WebAssembly cores, opt-in
QUIC/HTTP/3 WebTransport streaming with Reed-Solomon FEC, a two-level Profile and App Key access-control model with
Kids mode and a Save Sync trust boundary, 16-language localization, a built-in documentation viewer, unified
browser/native core channel management, Selkies streaming engine upgrades, and comprehensive front-door security
hardening.

### New systems and GPU-accelerated browser cores

- **Dreamcast (`dcemu`), GameCube (`gcemu`), and Switch 2 (`nx2emu`):** full library discovery, disc/container
  identification, on-demand disc streaming (including Dreamcast `.gdi` with companion track resolution and `.cdi` in
  both browsers and the app, plus GameCube `.rvz`/`.wia`/`.gcm`/`.ciso`/`.gcz` in the app), Dreamcast VMU and GameCube
  memory card sync (`cards/port1.sav`, `cards/port2.sav`), Switch 2 `saves/` archive persistence across streaming
  sessions, and persistent `programs/` cache symlinks alongside `shaders/` and `hot/`. All 26 emuforge emulators are
  now aligned between `frontend` and `emuserver`.
- **GPU-accelerated WebAssembly cores in browsers (`n64emu`, `dcemu`):** 22 of the 26 emulators now run locally in the
  browser as WebAssembly. `emuserver` packs and serves companion `<id>-gpu.mjs` GPU renderer scripts
  (`/api/cores/{id}/gpu.mjs`), exposes `requires_gpu` metadata, automatically hides local browser Play when a browser
  falls back to CPU drawing (`?draw=cpu` or software WebGL) while keeping server-side streaming available, synchronizes
  GPU packet presentation to `requestAnimationFrame`, and uses zero-delay `MessageChannel` worker catch-up ticks.

### Opt-in WebTransport (QUIC / HTTP/3 UDP streaming)

- **Shared QUIC/HTTP/3 UDP listener (`EMUSERVER_WEBTRANSPORT`, `EMUSERVER_WEBTRANSPORT_PORT`):** opt-in low-latency
  UDP streaming with Reed-Solomon FEC video datagrams (`selkies-wt`, `web/wt-socket.js`, `web/wt-repair.js`), unreliable
  Opus audio datagrams, and companion liveness WebSockets. Uses an auto-rotating 13-day ECDSA certificate pinned by
  SHA-256 hash (`serverCertificateHashes`) so WebTransport works even when HTTPS uses a self-signed certificate, and
  supports direct UDP (`8443/udp`) or a dedicated UDP port behind an HTTP reverse proxy
  ([install guide](install.md#webtransport-optional-low-latency-udp-streaming),
  [streaming](streaming.md#transports-websockets-webtransport-webrtc)).
- **Automatic UDP smoke test and single-encode Co-op mixing:** browsers (`POST /api/webtransport/probe`) and the native
  app verify real QUIC/UDP datagram round-trips before showing **Transport** (`WebSockets` / `WebTransport`) in
  **Menu -> Streaming**, switch transports live without restarting the game, persist the preference across launches and
  co-op joins, and mix WebTransport and WebSocket participants off the same single encode in Co-op rooms (tagging TCP
  fallback participants with a `WebSockets` / `WS` badge). Clients without WebTransport support (such as Safari/iOS) or
  behind HTTP tunnels stay on WebSockets automatically.

### Access control: Profiles, App Keys, Kids mode, and Save Sync boundary

- **Two-level virtual-user access model ([People and devices](people.md)):**
  - **Level-1 Profiles** act as key-based virtual users with a baseline access policy (`role`: `admin`, `user`, or
    `kids`, `can_issue_keys`, capability flags, `allowed_systems`, and Kids settings) and mint a primary **Profile Key**
    (`efk_...`) on creation with QR code, browser link, and pairing string, plus one-click **Regen Key** rotation
    (`POST /api/server/profiles/{id}/regenerate-key`) that cuts stale sessions without affecting child App Keys.
  - **Level-2 Scoped App Keys** allow profiles with **Can create own app keys** (`can_issue_keys: true`) to mint, edit,
    and revoke narrower device keys strictly bounded by `intersect(profile_policy, key_permissions)` so privilege
    escalation is impossible.
  - Removed legacy kiosk, switch-profile, and kids passkey flows in favor of the unified role and policy model.
- **Kids catalog and external login defaults:** admins can tag or untag games from the library (**Add to Kids** /
  **Remove from Kids**, `/api/kids/games`) to curate what `kids` profiles see, and configure a default profile policy
  (`EMUSERVER_NEW_USER_POLICY` or **New User Default Policy** in **Settings -> Server -> Sign-in**) for newly created
  OIDC and forward-auth logins.
- **Save Sync trust boundary (`allow_save_sync`) and local save fallback:** disabling **Save Sync** on a profile or App
  Key blocks server save/savestate reads and writes and runs streamed sessions with ephemeral storage (never staging or
  persisting DB saves), falling back cleanly to browser IndexedDB (`emuserver-local-saves-v1`, separate from ROM cache
  clearing) or local disk in the native app.
- **CLI key management:** added `emuserver key create`, `list`, and `revoke` for scripting and headless setup.

### Localization and built-in documentation viewer

- **16-language localization:** web chrome (`web/index.html`, `web/app.js`, `web/i18n.js`, `web/translations.js`) and
  the embedded WASM frontend are translated across 16 locales (`en`, `es`, `pt`, `fr`, `de`, `it`, `nl`, `pl`, `ru`,
  `tr`, `vi`, `da`, `ja`, `zh-CN`, `zh-TW`, `ko`), resolving `navigator.languages`, forwarding to WASM
  (`ef_set_locale`), and honoring `language = <code>` overrides in `settings.txt`.
- **In-app documentation viewer (`Settings -> Docs`):** `/api/docs/{repo}/{path}` proxies and caches official emuforge
  markdown documentation for `emuserver`, `frontend`, and every official emulator in `<data_dir>/docs_cache/` for 24
  hours, with stale-cache fallback when upstream is unreachable.

### Core management, streaming engine, and UX improvements

- **Unified browser and native core channels ([The emulators](cores.md)):** **Settings -> Cores** (sorted
  alphabetically) now switches both browser `.wasm` cores and native `forge-c` streaming cores together across **Own
  Build**, **Stable**, and **Nightly**. `/config/own-cores` accepts `.wasm`, `<id>-gpu.mjs`, and native `.so` builds;
  **Refresh** (`POST /api/cores/refresh`) and **Check Now** (`POST /api/cores/check`) reconcile added, modified, or
  deleted core files on disk without restarting and return structured summaries.
- **Selkies streaming engine upgrades (`ac3d326b3`):**
  - Adopted Selkies `AppEncoderKnobs`, app-managed primary congestion control, isolated `WsService` helpers, live FPS
    tracking, and dimension-change-only stream resize broadcasts.
  - Updated `selkies`, `selkies-wt`, `pixelflux`, and `pcmflux` with GPU DMA-BUF/VA-API/VCN/x264 encoder fixes
    (including refusing Intel Battlemage compressed DMA-BUFs on iHD VA-API), zero-copy `PushAudioEncoder::push_i16`
    with panic recovery, and congestion-control improvements (padding trains, stall resilience, slow-reader audio
    bounds).
  - Paced `Pace::Own` streaming audio sinks at each core's native `sound_rate` with 48 kHz resampling, and added
    proxy-safe `_ping,1` / `_pong` RTT probes in `web/stream-worker.js` so reverse proxies terminating WebSocket
    protocol pings do not skew congestion control.
- **Browser UX and container polish:**
  - Added staged login boot spinner, live folder rescan SSE status with `total` / `added` / `removed` counts, gzip
    uncompressed progress tracking (`X-Uncompressed-Length`), save-state and disc busy dialogs with a **Cancel** button
    and request abort, in-game fullscreen toggles executed inside the user gesture with synchronized browser state, and
    native client download links in the web UI.
  - Added `arm64` V4L2 and SBC video driver packages to the container image and updated NVIDIA driver setup guidance for
    host drivers **580+** and **595.80+** ([A GPU for streaming](install.md#a-gpu-for-streaming)).

### Security hardening and fixes

- **Front-door auth, proxy, and WebTransport hardening:**
  - Parse `X-Forwarded-For` right-to-left on raw bytes so client-injected left-side or non-ASCII bytes cannot evade IP
    bans behind a trusted reverse proxy.
  - Restrict untrusted-proxy lockout grace to non-internet peers so direct internet clients cannot bypass lockouts or
    bans with a forged `X-Forwarded-For` header.
  - Treat unexpected HTTP statuses (`204`/`205`, `301`/`308`, `400`/`404`/`405`, `5xx`) during forward-auth self-checks
    as `unreachable` instead of `guarded`.
  - Hide configured proxy header names on `/api/auth/proxy` from unauthenticated callers and clear `forged` for
    untrusted peers.
  - Validate live session `?wt=` tickets and stream ownership before upgrading `/webtransport/line` WebSockets, require
    active accounts (or valid room invites/tickets) on `/api/webtransport/probe`, and remove redundant
    `x-forwarded-proto` insertion on direct HTTPS connections.
- **Co-op and browser fixes:**
  - Touch controls in co-op rooms now fit cleanly above the room bar instead of stretching across the full viewport.
  - Opening an invite link to an ended room now shows a clear ended message instead of loading indefinitely.
  - Fixed profile modal double-prompting and stopped returning `403` on live ROM play reads when `allow_download` is
    disabled (while keeping local library downloads gated).

### Published artifacts

- **Container image (multi-arch `amd64` + `arm64v8`):** `ghcr.io/emuforge/emuserver:0.2.1` and
  `ghcr.io/emuforge/emuserver:latest`
- **Standalone Linux archives:** `emuserver-0.2.1-x86_64-linux.tar.gz` and `emuserver-0.2.1-aarch64-linux.tar.gz`
- **Verification:** `SHA256SUMS` and GitHub build provenance attestations (`gh attestation verify`)

### Documentation

[Install it and sign in](install.md) | [Your games](games.md) | [Playing](playing.md) |
[Playing together](coop.md) | [Saves and savestates](saves.md) | [The app with your server](app.md) |
[People and devices](people.md) | [How games stream from the server](streaming.md) |
[How discs are streamed](discs.md) | [The emulators](cores.md) | [Architecture](architecture.md) |
[HTTP API](api.md) | [Development](development.md)

## 0.1.4

Pipelined hardware streaming, PlayStation 2 (`ps2emu`) integration, pre-launch native core settings, and built-in
CGNAT breakout helpers for Cloudflare Tunnel and Tailscale.

### What is new

- **PlayStation 2 (`ps2emu`):** full library discovery, disc/ELF identification, 8 MB memory card sync, and default
  server-side streaming with zero-copy DMA-BUF encoding.
- **Built-in CGNAT helpers ([Behind CGNAT](tunnels.md)):** official `cloudflared` (named tunnel via `CLOUDFLARED_TOKEN`
  and temporary `CLOUDFLARED_QUICK_TUNNEL`) and `tailscale` / `tailscaled` (userspace networking with automatic HTTPS
  `tailscale serve` and public `TAILSCALE_FUNNEL`) wired into s6-overlay with automatic loopback trusted-proxy setup.
- **Pre-launch native core settings:** Global and Per-Game Core Settings in the browser UI now expose native-only cores
  (`n64emu`, `xbemu`, `ps2emu`) and merge native Vulkan settings (such as `render_scale`, `gpu`, `fxaa`, `anisotropy`)
  for dual WASM+native cores (`ps1emu`).

### Better

- **Dedicated encode worker + ABI 0.5 DMA-BUF ring:** `emuserver-session` now decouples VA-API, NVENC, and CPU video
  encoding onto a dedicated `emuserver-encode` thread so GPU rendering overlaps video encoding smoothly (eliminating
  high-scale stutter on integrated GPUs like Intel Alder Lake-N).
- **Persistent core caches:** ephemeral streaming sessions now persist core shader and JIT caches under
  `/config/cache/<emulator>/`.
- **Full streaming save sync:** server-side streaming now stages and persists memory cards (`ps2`, `psx`, `n64`
  Controller Paks) and Xbox HDD title saves (`UDATA` / `TDATA`) alongside cartridge battery saves, with periodic
  background autosaves and synchronized `Pace::Own` flushing on exit.
- **Trusted proxy IP detection:** added `CF-Connecting-IP` fallback when behind Cloudflare Tunnel.
- **Hardware GPU init and driver parity (`init-video`):** carried over `docker-baseimage-selkies` GPU device
  permission/group setup, automatic `LIBVA_DRIVER_NAME=i965` detection for older Intel GPUs (`vainfo`), Mesa
  DRI/GLES2/Gallium + `libnvidia-egl-gbm1` on both `amd64` and `arm64`, `__GL_SYNC_TO_VBLANK=0`, and `libx11-6` /
  `libxext6` so NVIDIA's `libGLX_nvidia.so.0` Vulkan ICD loads cleanly under `--runtime=nvidia`.

## 0.1.3

The library scan of the app's 0.2.4.

### What is new

- **New games are listed by their names at once,** with title lists for 21 systems. The contents of each file are read
  after it, several files at a time, and decide which game it is.
- **More folders are recognized:** a folder inside a console's (`psx/RPGs`), and one with a name of its own whose files
  can only be one console's (`.sfc`, `.z64`).
- **Hide Unidentified Games** in **Settings → Library**.

### Better

- Saves are kept by a game's contents and never by its name alone, as before: a file that is renamed keeps its saves, and
  two versions with one name have their own.

## 0.1.2

Games that run on the server, and playing them together.

### What is new

- **Streaming:** a game runs on the server, and its picture and sound come to a browser or the app. The N64 and the
  Xbox play in a browser this way. The picture has the size of your screen, a GPU encodes it where the server has one, and
  saves and savestates are the same as ever ([how](streaming.md)). The streaming is [Selkies](https://selkies.io/).
- **Playing together:** **Co-op** starts a game in a room for up to four players, and more who watch. People with a
  profile see a red **LIVE** light and ask to come in, and a friend comes in by a link, with neither an account nor the
  app ([how](coop.md)).
- **The room's bar** under the game: who is there, who holds which controller, the chat, and the server's games, of which
  the host starts the next one while everybody stays. It is laid out as SealSkin's collaboration room.
- **Webcams and voices** in a room, between browsers and the app. A browser needs HTTPS for them.
- **Signing in with an account** of your auth provider: OpenID Connect, or a proxy that signs people in
  ([how](signin.md)). There is a [stack](stack.md) with user names and passwords, a free domain and its certificate for a
  server without a provider. Keys work as before.
- **Behind a reverse proxy:** examples for Caddy, nginx, SWAG, Traefik and Nginx Proxy Manager ([how](reverse-proxy.md)),
  and a card in the settings that says what the server sees of the proxy.
- **Bans:** an address on the internet that guesses keys is refused for an hour ([how](internet.md#bans)).

### Better

- The log has no keys. The root key is in `/config/root_key`.
- The app's screens for a phone, in the browser too: larger rows, and menus inside the screen's edges.

### Not yet

- Webcams and voices were not tried in Safari.
- The app has no picture of a stream in full color (4:4:4). Its decoders for H.265, AV1 and VP9 were not tried on Windows,
  iOS or an NVIDIA GPU.

## 0.1.1

Full mobile touch parity in the browser: both the interface and in-game per-console touch controllers now work on phones and tablets.

### What is new

- **Mobile interface touch gestures**: touch-and-drag vertical and horizontal scrolling across the library, system tabs, settings, and pause menu using forge-app's shared DPI-scaled gesture recognizer, with rubber-band overscroll, kinetic fling, direct 1:1 slider dragging, tap-on-release selection, and safe-area inset handling.
- **In-game per-console touch controller overlays**: the shared multi-touch virtual controllers from the native app now render over WebAssembly cores in the browser (Overlay and Bezel modes, portrait and landscape layouts, 8-way D-pad, thumb-rolling face buttons, analog sticks, arcade sticks and pedals, on-screen Menu button, and live WYSIWYG editing in the in-game Pause Menu, synced per profile on the server).
- **Physical gamepad auto-hide and direct screen taps**: pressing a physical gamepad hides the on-screen buttons and expands the game picture automatically; tapping the screen brings them back. Taps on the game screen outside controls still pass through for DS touchscreens, light guns, and paddles.
- **Dynamic controller switching support**: the browser worker now forwards initial and live mid-game controller hints (such as per-game arcade layouts and PlayStation DualShock activation) as updated emulator cores are released.

## 0.1.0 - Alpha baseline

The first release of emuserver: your own games, on your own server, in any browser and in the emuforge app.

### What alpha means

emuserver works, and is tested by people and by programs. It is also new, and has run on few computers so far.

- **Expect rough edges.** Some browsers, networks and libraries will show what we have not seen.
- **Screens, settings and the API can still change** from one release to the next.
- **Back up `/config`** before an update. It has everybody's saves. Your games are only read, and never changed.
- **Keep it at home for now,** or behind a VPN or a proxy with a trusted certificate. Signing in is by key, and there is no
  lockout after wrong ones yet.
- **The emulators have their own versions.** [Each one's page](https://emuforge.org/#emulators) says which games run, and how far.

What you find helps most now: [tell us](https://github.com/emuforge/emuserver/issues), or point your agent at the
[harness](https://github.com/emuforge/harness).

### What it does

**Library**

- Your game folders as one library, with the folder names that other front ends use. They are only read.
- Games are known by what is in them. Regions, revisions and discs of a game are one entry.
- Names, texts and pictures are looked up when an admin asks for it, once for everybody, and can be changed by hand.

**Playing**

- 20 emulators play in the browser, and the two others, for the N64 and the Xbox, in the app.
- The page is the emuforge app itself, as WebAssembly: its themes, menus and settings. It is drawn on the GPU, or on the
  processor where there is none.
- Discs are streamed, in a browser and in the app: PlayStation, Mega CD, PC Engine CD and Neo Geo CD, and Xbox games in the app.
- The app's menu over a game: volume, picture, controls, save slots, and the emulator's own settings, for a game or a console.
- Gamepads for several players, keyboards, mice, light guns, and a DS's touch screen.

**Saves**

- Saves and savestates are the same on every device. Each has its device and its date, and an older one can be taken into
  use again.
- Ten slots of savestates with pictures, the same ten everywhere.

**People and devices**

- A profile for each person, and a key for each device, as a QR code or as text.
- The app pairs by scanning the code, or with the key's text.
- The app downloads games from the server into its own library, to play without it.

**The server**

- One container for x86-64 and arm64, with HTTPS from the first start, and with a certificate of your own if you have one.
- It gets the emulators by itself, and looks for newer ones each day. An admin chooses Stable or Nightly for each.

### Not yet

- Buttons on a touch screen in the browser. The app has them.
- The N64 and the Xbox in the browser.
- Changing discs while a game runs, but for the PlayStation.
- Arcade games with a hard disk or CD of their own.
- Discs in a `.zip` are fetched whole before they start. Use `.chd`.

### What comes next

Games that run on the server with their picture streamed, playing together with several people and screens, and signing in with
other services.
