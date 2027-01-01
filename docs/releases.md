# Releases

## 0.1.5

### What is new

- **Dreamcast (`dcemu`), GameCube (`gcemu`), and Switch 2 (`nx2emu`):** full library discovery, default server-side
  streaming, Dreamcast VMU and GameCube memory card sync (`cards/port1.sav`, `cards/port2.sav`), Switch 2 `saves/`
  archive persistence across streaming sessions, and persistent `programs/` cache symlinks alongside `shaders/` and
  `hot/`. All 26 emuforge emulators are now aligned between `frontend` and `emuserver`.
- **Selkies HEAD sync (`ac3d326b3`):** updated `emuserver` (`selkies-wt`) and `emuserver-session` (`selkies`,
  `pixelflux`, `pcmflux`) with GPU DMA-BUF/VA-API/VCN/x264 encoder fixes (including refusing Intel Battlemage
  compressed DMA-BUFs on iHD VA-API), zero-copy `PushAudioEncoder::push_i16` + panic recovery, congestion control
  improvements (padding trains, stall resilience, slow-reader audio bounds), and security hardening.
- **Proxy-safe stream RTT probes (`_ping,1`):** `web/stream-worker.js` now advertises `_ping,1` and responds to
  Selkies' `_ping,<n>` probes with `_pong,<n>`, keeping RTT measurements accurate behind reverse proxies that terminate
  WebSocket protocol pings.

### Fixed

- **Front-door auth and proxy hardening:** parse `X-Forwarded-For` right-to-left on raw bytes so client-injected
  garbage or non-ASCII bytes on the left cannot evade IP bans behind a trusted reverse proxy; restrict untrusted-proxy
  lockout grace to non-internet peers so direct internet clients cannot bypass lockouts or bans with a forged
  `X-Forwarded-For` header; treat unexpected HTTP statuses (`204`/`205`, `301`/`308`, `400`/`404`/`405`, `5xx`) during
  forward-auth self-checks as `unreachable` instead of `guarded`; hide configured proxy header names on `/api/auth/proxy`
  from unauthenticated callers and clear `forged` for untrusted peers; validate live session `?wt=` tickets (and stream
  ownership) before upgrading `/webtransport/line` WebSockets; require active accounts on `/api/webtransport/probe`; and
  remove the redundant `x-forwarded-proto` insert on direct HTTPS connections.
- **Touch controls in a co-op room:** in the browser, the buttons and sticks are drawn where they are pressed, above
  the room's bar. They were stretched over the whole height of the page.
- **An invite link to a room that has ended:** the page says that the room has ended or the link is no longer valid,
  in place of loading without end.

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
