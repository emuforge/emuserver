# The emulators

The server gets emuforge's own emulators by itself, when a game of theirs is there, and looks for newer ones once
a day.

![Settings, Cores](pictures/cores-dark.webp)

**Settings → Cores** has a switch for each, for everybody on the server: **Stable** is the last release, and
**Nightly** is the newest build. Where you put a build of your own (`<id>.wasm`) into `/config/own-cores`, it is a
choice too.

In the data folder, `web-cores` has the emulators for browsers. `cores` has the native ones of systems with
discs, and of the arcade: the server asks them what a disc or an arcade game is.
