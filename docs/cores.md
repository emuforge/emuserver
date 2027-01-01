# The emulators

emuforge's emulators are called cores. All 26 emuforge emulators have stable releases, and the server gets them by
itself from emuforge's releases for the consoles that you have games of when the first such game is there. It looks for
newer ones once a day.

![Settings, Cores](pictures/cores-dark.webp)

**Settings → Cores** lists every emulator alphabetically and switches **both** its browser WebAssembly core and its
native server core together, for everybody on the server:

- **Stable** is the latest stable release (the default).
- **Nightly** is the newest build that passed its tests.
- **Own Build** is available when you put a core of your own into `/config/own-cores`: a browser core (`<id>.wasm`,
  plus an optional `<id>-gpu.mjs` companion GPU renderer for GPU-accelerated cores such as `n64emu` and `dcemu`) and/or
  a native `forge-c` shared library (`lib<id>_libretro.so`).

**Refresh** reconciles `own-cores/`, `web-cores/`, and `cores/` against disk immediately (picking up added, modified, or
deleted core files without restarting the server), and **Check Now** queries the release hub right away.

A browser that has a core asks for another one only when there is a newer one, so a game starts without waiting for it.
Browser cores that require a hardware GPU (`n64emu`, `dcemu`) automatically hide local browser Play if the browser falls
back to CPU drawing (`?draw=cpu` or software WebGL), while keeping server-side streaming available.

## Why there are two kinds

| Folder in `/config` | What | For |
|---|---|---|
| `web-cores` | Packed WebAssembly cores (and sidecar `<id>-gpu.mjs` scripts) | Browsers: 22 of the 26 emulators run locally in the page. |
| `cores` | Native `forge-c` libraries (`lib<id>_libretro.so`) | The server: identifies discs, Switch 2 containers, and arcade sets, and runs streamed sessions (`emuserver-session`). |
| `own-cores` | Admin-supplied `.wasm`, `<id>-gpu.mjs`, and native `.so` builds | Local overrides used when **Own Build** is selected or downloads are disabled. |

The server runs native cores both to identify disc/arcade games and to stream games (the 4 native-only consoles: Xbox,
PlayStation 2, GameCube, and Switch 2, plus any other console launched with **Stream** or **Co-op**) through
`emuserver-session`. The app has native cores of its own, and gets them the same way.

## Without the internet

`EMUSERVER_CORE_DOWNLOADS=off` turns all hub downloads off. Put the cores into `/config/own-cores` then: each
emulator's release on GitHub includes `<id>-wasm32.zip` for browsers and `<id>-<arch>-linux-libretro.zip` for native
server identification and streaming.
