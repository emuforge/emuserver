# The emulators

emuforge's emulators are called cores. The server gets them by itself, from emuforge's releases: those for the consoles
that you have games of, when the first such game is there. It looks for newer ones once a day.

![Settings, Cores](pictures/cores-dark.webp)

**Settings → Cores** has a switch for each, for everybody on the server:

- **Stable** is the last release.
- **Nightly** is the newest build that passed its tests.
- **Own Build** is there when you put a core of your own into `/config/own-cores` (`<id>.wasm`, such as `gbemu.wasm`).

A browser that has a core asks for another one only when there is a newer one, so a game starts without waiting for it.

## Why there are two kinds

| Folder in `/config` | What | For |
|---|---|---|
| `web-cores` | WebAssembly | Browsers: this is what plays there. |
| `cores` | Native ones, of consoles with discs and of the arcade | The server: they say which game a disc or an arcade set is. |

The server plays no games itself. It asks the native core, as only that knows how its console tells one disc from another.
The app has native cores of its own, and gets them the same way.

## Without the internet

`EMUSERVER_CORE_DOWNLOADS=off` turns all of it off. Put the cores into `/config/own-cores` then: each emulator's release on
GitHub has one as `<id>-wasm32.zip`.
